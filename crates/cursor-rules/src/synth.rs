//! Stringent rules, level-based synthesis and the sequence check (design.md, section 5; plan,
//! section 7).
//!
//! For a clause with positive literals `P` and negative literals `N`:
//!
//! - its **A-B rule** (Eq. 11) is `min pos(N) < max pos(P)`: some update in `N` is applied before
//!   the last update in `P`, so no prefix of the sequence makes the clause true;
//! - its **stringent rule** is "every update in `N` before every update in `P`". The paper's
//!   Eq. 12 prints `P` as the pre-group, which contradicts Eq. 11 and would walk the network into
//!   the violating state; this crate puts `N` first.

use std::fmt;

use crate::clause::{ClauseDb, Lit, UpdateId};

/// Updates grouped by level. `levels[0]` is applied first; inside a level updates are in
/// ascending id.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Levels {
    /// Per update: one plus the length of the longest chain of updates that the stringent rules
    /// force after it. Updates that nothing must follow (including updates in no clause) have
    /// level 1. Higher levels are applied first.
    pub level_of: Vec<u32>,
    /// `levels[i]` holds the updates with `level_of == levels.len() - i`, ascending.
    pub levels: Vec<Vec<UpdateId>>,
}

/// Why [`synthesize_levels`] found no order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SynthError {
    /// The clause has no positive or no negative literal (or none at all). Such a violation holds
    /// in the initial or the target configuration, which must be reported before synthesis.
    Malformed {
        /// Clause index.
        clause: usize,
    },
    /// The clause names an update outside `0..num_updates`.
    UpdateOutOfRange {
        /// Clause index.
        clause: usize,
        /// The update.
        update: UpdateId,
    },
    /// The stringent rules are cyclic: `updates[i]` must precede `updates[(i + 1) % len]`
    /// because of clause `clauses[i]` (it has `updates[i]` in `N` and `updates[(i + 1) % len]`
    /// in `P`). The cycle starts at its smallest update id.
    Cycle {
        /// The updates on the cycle, in order.
        updates: Vec<UpdateId>,
        /// For each step, the index of a clause that forces it.
        clauses: Vec<usize>,
    },
}

impl fmt::Display for SynthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SynthError::Malformed { clause } => {
                write!(f, "clause {clause} lacks a positive or a negative literal")
            }
            SynthError::UpdateOutOfRange { clause, update } => {
                write!(
                    f,
                    "clause {clause} names update {update}, which does not exist"
                )
            }
            SynthError::Cycle { updates, clauses } => {
                write!(f, "the stringent rules are cyclic:")?;
                for (i, (u, c)) in updates.iter().zip(clauses).enumerate() {
                    let next = updates[(i + 1) % updates.len()];
                    write!(f, " {u} before {next} (clause {c});")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for SynthError {}

/// Why [`check_sequence`] rejected a sequence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckError {
    /// The sequence is not a permutation of `0..num_updates`.
    NotAPermutation,
    /// The clause names an update outside `0..num_updates`.
    UpdateOutOfRange {
        /// Clause index.
        clause: usize,
    },
    /// Some prefix of the sequence makes the clause true (its A-B rule fails). The smallest such
    /// clause index is reported.
    Violated {
        /// Clause index.
        clause: usize,
    },
}

impl fmt::Display for CheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CheckError::NotAPermutation => write!(f, "the sequence is not a permutation"),
            CheckError::UpdateOutOfRange { clause } => {
                write!(f, "clause {clause} names an update outside the sequence")
            }
            CheckError::Violated { clause } => {
                write!(f, "the sequence makes clause {clause} true")
            }
        }
    }
}

impl std::error::Error for CheckError {}

/// For each clause, whether it holds both `v_u` and `NOT v_u` for some `u`: such a clause is
/// never true, so it imposes no rule. `mark` has one entry per update and is reused across
/// clauses (it stores the clause index, so it never needs clearing).
#[inline]
pub(crate) fn contradictory(c: &[Lit], index: u32, mark: &mut [u32]) -> bool {
    for l in c {
        if l.is_positive() {
            mark[l.update() as usize] = index;
        }
    }
    c.iter()
        .any(|l| l.is_negative() && mark[l.update() as usize] == index)
}

/// Builds the stringent graph and layers it (plan, section 7).
///
/// Nodes are the updates `0..num_updates` plus one hub per clause, with edges `N -> hub -> P`,
/// so a clause costs `|N| + |P|` edges instead of `|N| * |P|`. Kahn's algorithm gives a
/// topological order, and one pass over it in reverse gives longest-path levels counted in
/// updates (hubs add no level). This is the fixpoint that the paper's repeated "align and push"
/// converges to, in linear time.
///
/// Clauses with both polarities of one update are never true and are skipped.
pub fn synthesize_levels(db: &ClauseDb, num_updates: usize) -> Result<Levels, SynthError> {
    let n = num_updates;
    let m = db.len();
    let total = n + m;
    assert!(
        total < u32::MAX as usize,
        "too many updates and clauses for u32 node ids"
    );

    // Validate, find skipped clauses, count degrees.
    let mut active = vec![true; m];
    let mut mark = vec![u32::MAX; n];
    let mut out_deg = vec![0u32; total + 1];
    let mut in_deg = vec![0u32; total];
    for (c, act) in active.iter_mut().enumerate() {
        let lits = db.clause(c);
        if let Some(l) = lits.iter().find(|l| l.update() as usize >= n) {
            return Err(SynthError::UpdateOutOfRange {
                clause: c,
                update: l.update(),
            });
        }
        let has_pos = lits.iter().any(|l| l.is_positive());
        let has_neg = lits.iter().any(|l| l.is_negative());
        if !(has_pos && has_neg) {
            return Err(SynthError::Malformed { clause: c });
        }
        if contradictory(lits, c as u32, &mut mark) {
            *act = false;
            continue;
        }
        let hub = n + c;
        for l in lits {
            let u = l.update() as usize;
            if l.is_negative() {
                out_deg[u + 1] += 1;
                in_deg[hub] += 1;
            } else {
                out_deg[hub + 1] += 1;
                in_deg[u] += 1;
            }
        }
    }
    drop(mark);

    // Forward CSR (`out_deg` becomes the offsets).
    for i in 0..total {
        out_deg[i + 1] += out_deg[i];
    }
    let offsets = out_deg;
    let mut fill: Vec<u32> = offsets[..total].to_vec();
    let mut targets = vec![0u32; offsets[total] as usize];
    for (c, _) in active.iter().enumerate().filter(|(_, &a)| a) {
        let hub = (n + c) as u32;
        for l in db.clause(c) {
            let u = l.update();
            let (from, to) = if l.is_negative() { (u, hub) } else { (hub, u) };
            targets[fill[from as usize] as usize] = to;
            fill[from as usize] += 1;
        }
    }
    drop(fill);
    let succ = |v: usize| &targets[offsets[v] as usize..offsets[v + 1] as usize];

    // Kahn's algorithm; `order` doubles as the FIFO queue.
    let mut remaining = in_deg;
    let mut order: Vec<u32> = (0..total as u32)
        .filter(|&v| remaining[v as usize] == 0)
        .collect();
    order.reserve(total - order.len());
    let mut head = 0;
    while head < order.len() {
        let v = order[head] as usize;
        head += 1;
        for &w in succ(v) {
            let r = &mut remaining[w as usize];
            *r -= 1;
            if *r == 0 {
                order.push(w);
            }
        }
    }
    if order.len() < total {
        return Err(find_cycle(n, &offsets, &targets, &remaining));
    }

    // Longest path to a sink, counting updates only.
    let mut val = vec![0u32; total];
    for &v in order.iter().rev() {
        let v = v as usize;
        let best = succ(v).iter().map(|&w| val[w as usize]).max().unwrap_or(0);
        val[v] = if v < n { best + 1 } else { best };
    }
    val.truncate(n);
    let num_levels = val.iter().copied().max().unwrap_or(0) as usize;
    let mut levels = vec![Vec::new(); num_levels];
    for (u, &lv) in val.iter().enumerate() {
        levels[num_levels - lv as usize].push(u as UpdateId);
    }
    Ok(Levels {
        level_of: val,
        levels,
    })
}

/// Extracts one cycle from the nodes Kahn's algorithm could not emit (`remaining > 0`). Each of
/// them has a predecessor that is also left, so walking predecessors from any of them must close
/// a cycle. Only runs on failure, so it may build the reverse graph.
fn find_cycle(n: usize, offsets: &[u32], targets: &[u32], remaining: &[u32]) -> SynthError {
    let total = remaining.len();
    let left = |v: usize| remaining[v] > 0;
    // Reverse CSR restricted to nodes that are left; predecessor lists ascend.
    let mut pstart = vec![0u32; total + 1];
    for v in (0..total).filter(|&v| left(v)) {
        for &w in &targets[offsets[v] as usize..offsets[v + 1] as usize] {
            if left(w as usize) {
                pstart[w as usize + 1] += 1;
            }
        }
    }
    for i in 0..total {
        pstart[i + 1] += pstart[i];
    }
    let mut fill = pstart.clone();
    let mut preds = vec![0u32; pstart[total] as usize];
    for v in (0..total).filter(|&v| left(v)) {
        for &w in &targets[offsets[v] as usize..offsets[v + 1] as usize] {
            if left(w as usize) {
                preds[fill[w as usize] as usize] = v as u32;
                fill[w as usize] += 1;
            }
        }
    }

    // Every hub that is left has an update predecessor that is left, so some update is left.
    let start = (0..n)
        .find(|&v| left(v))
        .expect("a cycle passes through an update");
    const UNSEEN: u32 = u32::MAX;
    let mut seen_at = vec![UNSEEN; total];
    let mut path: Vec<u32> = Vec::new();
    let mut cur = start;
    while seen_at[cur] == UNSEEN {
        seen_at[cur] = path.len() as u32;
        path.push(cur as u32);
        // The smallest predecessor that is left, for a deterministic answer.
        cur = preds[pstart[cur] as usize] as usize;
    }
    // `path` runs backwards along edges; the cycle is path[seen_at[cur]..], reversed.
    let mut cycle: Vec<u32> = path[seen_at[cur] as usize..].to_vec();
    cycle.reverse();
    // Rotate so that the cycle starts at its smallest update.
    let first = (0..cycle.len())
        .filter(|&i| (cycle[i] as usize) < n)
        .min_by_key(|&i| cycle[i])
        .expect("cycle has an update");
    cycle.rotate_left(first);
    // Updates and hubs alternate: u0, h0, u1, h1, ...
    let mut updates = Vec::new();
    let mut clauses = Vec::new();
    for (i, &v) in cycle.iter().enumerate() {
        if i % 2 == 0 {
            debug_assert!((v as usize) < n);
            updates.push(v);
        } else {
            debug_assert!((v as usize) >= n);
            clauses.push(v as usize - n);
        }
    }
    SynthError::Cycle { updates, clauses }
}

/// Concatenates the levels: the update sequence, first update first.
pub fn sequence(levels: &Levels) -> Vec<UpdateId> {
    levels.levels.iter().flatten().copied().collect()
}

/// Checks a sequence against every clause in linear time: `seq` must be a permutation of
/// `0..num_updates`, and every clause must satisfy its A-B rule `min pos(N) < max pos(P)`
/// (with the minimum over an empty set infinite and the maximum over an empty set minus
/// infinity), i.e. no prefix of the sequence makes the clause true. Clauses with both polarities
/// of one update are never true and always pass.
///
/// This evaluates the rules along the sequence (design.md, ground rule 1); it does not recompute
/// routing.
pub fn check_sequence(
    db: &ClauseDb,
    seq: &[UpdateId],
    num_updates: usize,
) -> Result<(), CheckError> {
    if seq.len() != num_updates {
        return Err(CheckError::NotAPermutation);
    }
    let mut pos = vec![u32::MAX; num_updates];
    for (i, &u) in seq.iter().enumerate() {
        match pos.get_mut(u as usize) {
            Some(p) if *p == u32::MAX => *p = i as u32,
            _ => return Err(CheckError::NotAPermutation),
        }
    }
    let mut mark = vec![u32::MAX; num_updates];
    for c in 0..db.len() {
        let lits = db.clause(c);
        if lits.iter().any(|l| l.update() as usize >= num_updates) {
            return Err(CheckError::UpdateOutOfRange { clause: c });
        }
        let mut min_n = i64::MAX;
        let mut max_p = -1i64;
        for l in lits {
            let p = pos[l.update() as usize] as i64;
            if l.is_negative() {
                min_n = min_n.min(p);
            } else {
                max_p = max_p.max(p);
            }
        }
        if min_n < max_p {
            continue;
        }
        if contradictory(lits, c as u32, &mut mark) {
            continue;
        }
        return Err(CheckError::Violated { clause: c });
    }
    Ok(())
}
