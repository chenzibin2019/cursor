//! Literals, the clause database and its normalization (design.md, section 5; plan, section 6).

use std::cmp::Ordering;

/// Dense update index, as in `cursor_model::Network::updates`.
pub type UpdateId = u32;

/// A literal of a violation cube: `v_u` (positive, "u is applied") or `NOT v_u` (negative).
/// Encoded as `u << 1 | negative`, so literals sort by update, positive first.
#[derive(Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct Lit(u32);

impl Lit {
    /// Largest update id a literal can hold.
    pub const MAX_UPDATE: UpdateId = u32::MAX >> 1;

    /// The literal `v_u` (positive) or `NOT v_u`.
    #[inline]
    pub fn new(u: UpdateId, positive: bool) -> Lit {
        debug_assert!(
            u <= Self::MAX_UPDATE,
            "update id {u} too large for a literal"
        );
        Lit(u << 1 | (!positive) as u32)
    }
    /// The positive literal `v_u`: the update is applied.
    #[inline]
    pub fn pos(u: UpdateId) -> Lit {
        Lit::new(u, true)
    }
    /// The negative literal `NOT v_u`: the update is not applied.
    #[inline]
    pub fn neg(u: UpdateId) -> Lit {
        Lit::new(u, false)
    }
    /// The update of this literal.
    #[inline]
    pub fn update(self) -> UpdateId {
        self.0 >> 1
    }
    /// True for `v_u`.
    #[inline]
    pub fn is_positive(self) -> bool {
        self.0 & 1 == 0
    }
    /// True for `NOT v_u`.
    #[inline]
    pub fn is_negative(self) -> bool {
        self.0 & 1 == 1
    }
    /// The opposite literal.
    #[inline]
    pub fn negated(self) -> Lit {
        Lit(self.0 ^ 1)
    }
    /// The encoded value `u << 1 | negative`.
    #[inline]
    pub fn raw(self) -> u32 {
        self.0
    }
    /// A literal from its encoded value.
    #[inline]
    pub fn from_raw(raw: u32) -> Lit {
        Lit(raw)
    }
}

/// Counters reported by [`ClauseDb::normalize`].
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct NormalizeStats {
    /// Clauses before normalization.
    pub input: usize,
    /// Dropped because they contain both `v_u` and `NOT v_u` (never true).
    pub contradictory: usize,
    /// Dropped as duplicates of another clause.
    pub duplicates: usize,
    /// Dropped because another clause is a subset of them.
    pub subsumed: usize,
    /// Clauses after normalization.
    pub output: usize,
}

/// Clauses in SAT-solver layout: one flat literal array, one start offset per clause and one
/// provenance id per clause (for diagnostics, for example the property instance that produced
/// it).
///
/// A clause is a violation cube: it is true in exactly the states in which all its positive
/// literals' updates are applied and none of its negative literals' updates are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClauseDb {
    lits: Vec<Lit>,
    /// `starts[i]..starts[i + 1]` is clause `i`; `starts[0] == 0`.
    starts: Vec<u32>,
    provenance: Vec<u32>,
}

impl Default for ClauseDb {
    fn default() -> Self {
        Self::new()
    }
}

/// 64-bit signature of a set of literals: one bit per literal, chosen by a multiplicative hash.
/// If `sig(c) & !sig(d) != 0`, `c` cannot be a subset of `d`.
#[inline]
fn signature(lits: &[Lit]) -> u64 {
    lits.iter().fold(0u64, |s, l| {
        s | 1u64 << (l.raw().wrapping_mul(0x9E37_79B9) >> 26)
    })
}

/// Both slices sorted ascending: is `small` a subset of `big`?
#[inline]
fn is_subset(small: &[Lit], big: &[Lit]) -> bool {
    let mut j = 0;
    for &l in small {
        loop {
            if j == big.len() || big[j] > l {
                return false;
            }
            j += 1;
            if big[j - 1] == l {
                break;
            }
        }
    }
    true
}

impl ClauseDb {
    /// An empty database.
    pub fn new() -> Self {
        ClauseDb {
            lits: Vec::new(),
            starts: vec![0],
            provenance: Vec::new(),
        }
    }

    /// An empty database with room for `clauses` clauses and `lits` literals.
    pub fn with_capacity(clauses: usize, lits: usize) -> Self {
        let mut starts = Vec::with_capacity(clauses + 1);
        starts.push(0);
        ClauseDb {
            lits: Vec::with_capacity(lits),
            starts,
            provenance: Vec::with_capacity(clauses),
        }
    }

    /// Appends one clause. Literals may come in any order and may repeat; [`Self::normalize`]
    /// cleans that up.
    ///
    /// # Panics
    /// If the database would hold more than `u32::MAX` literals.
    pub fn push(&mut self, lits: &[Lit], provenance: u32) {
        self.lits.extend_from_slice(lits);
        let end =
            u32::try_from(self.lits.len()).expect("clause database exceeds u32::MAX literals");
        self.starts.push(end);
        self.provenance.push(provenance);
    }

    /// Appends every clause of `other`, keeping its provenance ids.
    pub fn append(&mut self, other: &ClauseDb) {
        let base = self.lits.len();
        self.lits.extend_from_slice(&other.lits);
        u32::try_from(self.lits.len()).expect("clause database exceeds u32::MAX literals");
        self.starts
            .extend(other.starts[1..].iter().map(|&s| s + base as u32));
        self.provenance.extend_from_slice(&other.provenance);
    }

    /// Removes every clause.
    pub fn clear(&mut self) {
        self.lits.clear();
        self.starts.truncate(1);
        self.provenance.clear();
    }

    /// Number of clauses.
    #[inline]
    pub fn len(&self) -> usize {
        self.provenance.len()
    }

    /// True if there are no clauses.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.provenance.is_empty()
    }

    /// Total number of literals over all clauses.
    #[inline]
    pub fn num_lits(&self) -> usize {
        self.lits.len()
    }

    /// Where each clause starts among all the literals, and then the number of literals.
    #[inline]
    pub(crate) fn starts(&self) -> &[u32] {
        &self.starts
    }

    /// The literals of clause `i`.
    #[inline]
    pub fn clause(&self, i: usize) -> &[Lit] {
        &self.lits[self.starts[i] as usize..self.starts[i + 1] as usize]
    }

    /// The provenance id of clause `i`.
    #[inline]
    pub fn provenance(&self, i: usize) -> u32 {
        self.provenance[i]
    }

    /// Clauses with their provenance ids, in order.
    pub fn iter(&self) -> impl Iterator<Item = (&[Lit], u32)> + '_ {
        (0..self.len()).map(move |i| (self.clause(i), self.provenance[i]))
    }

    /// Brings the database into canonical form:
    ///
    /// 1. literals inside each clause are sorted and repeated literals removed;
    /// 2. clauses holding both `v_u` and `NOT v_u` are dropped (they are never true);
    /// 3. clauses are sorted by length, then lexicographically by literals, then by provenance;
    /// 4. of equal clauses only the one with the smallest provenance id is kept;
    /// 5. every clause that is a superset of another clause is dropped: it is implied by the
    ///    smaller one (whose A-B rule it contains), and its stringent rule would only add
    ///    constraints.
    ///
    /// Step 5 uses occurrence lists and 64-bit literal signatures as SAT preprocessors do: for
    /// each remaining clause in ascending length, the occurrence list of its rarest literal is
    /// scanned for supersets. The result depends only on the multiset of (clause, provenance)
    /// pairs, not on their insertion order.
    pub fn normalize(&mut self) -> NormalizeStats {
        let mut stats = NormalizeStats {
            input: self.len(),
            ..NormalizeStats::default()
        };
        self.clean_clauses(&mut stats);
        self.sort_and_dedup(&mut stats);
        self.remove_subsumed(&mut stats);
        stats.output = self.len();
        stats
    }

    /// Steps 1 and 2, compacting in place.
    fn clean_clauses(&mut self, stats: &mut NormalizeStats) {
        let n = self.len();
        let mut w = 0usize; // write position in `lits`
        let mut kept = 0usize; // clauses kept so far
                               // `starts[i + 1]` is still original at iteration `i` (writes go to `starts[..=kept]`,
                               // `kept <= i`), but `starts[i]` may have been overwritten, so carry it over.
        let mut next = 0usize;
        for i in 0..n {
            let e = self.starts[i + 1] as usize;
            let s = std::mem::replace(&mut next, e);
            let c = &mut self.lits[s..e];
            c.sort_unstable();
            // Dedup in place.
            let mut len = 0;
            for r in 0..c.len() {
                if len == 0 || c[len - 1] != c[r] {
                    c[len] = c[r];
                    len += 1;
                }
            }
            // Sorted by raw value, so `v_u` and `NOT v_u` are adjacent.
            if c[..len].windows(2).any(|p| p[0].update() == p[1].update()) {
                stats.contradictory += 1;
                continue;
            }
            self.lits.copy_within(s..s + len, w);
            w += len;
            self.provenance[kept] = self.provenance[i];
            kept += 1;
            self.starts[kept] = w as u32;
        }
        self.lits.truncate(w);
        self.starts.truncate(kept + 1);
        self.provenance.truncate(kept);
    }

    /// Steps 3 and 4: rebuild the arrays in canonical order without duplicates.
    fn sort_and_dedup(&mut self, stats: &mut NormalizeStats) {
        /// Sort key: length and the first three literals packed into two words, so most
        /// comparisons never touch the literal array.
        #[derive(Copy, Clone)]
        struct Key {
            k0: u64,
            k1: u64,
            prov: u32,
            idx: u32,
        }
        let n = self.len();
        let mut keys: Vec<Key> = (0..n)
            .map(|i| {
                let c = self.clause(i);
                let lit = |j: usize| c.get(j).map_or(0, |l| l.raw() as u64);
                Key {
                    k0: (c.len() as u64) << 32 | lit(0),
                    k1: lit(1) << 32 | lit(2),
                    prov: self.provenance[i],
                    idx: i as u32,
                }
            })
            .collect();
        let lits = &self.lits;
        let starts = &self.starts;
        let tail = |i: u32| {
            let s = starts[i as usize] as usize;
            let e = starts[i as usize + 1] as usize;
            &lits[(s + 3).min(e)..e]
        };
        keys.sort_unstable_by(|a, b| {
            (a.k0, a.k1)
                .cmp(&(b.k0, b.k1))
                .then_with(|| {
                    // Equal length; only clauses longer than three literals have a tail.
                    if (a.k0 >> 32) > 3 {
                        tail(a.idx).cmp(tail(b.idx))
                    } else {
                        Ordering::Equal
                    }
                })
                .then(a.prov.cmp(&b.prov))
                .then(a.idx.cmp(&b.idx))
        });

        let mut new_lits = Vec::with_capacity(self.lits.len());
        let mut new_starts = Vec::with_capacity(n + 1);
        let mut new_prov = Vec::with_capacity(n);
        new_starts.push(0u32);
        let mut prev: Option<u32> = None;
        for k in &keys {
            let c = self.clause(k.idx as usize);
            if let Some(p) = prev {
                if self.clause(p as usize) == c {
                    // Same clause; the earlier one has the smaller provenance id.
                    stats.duplicates += 1;
                    continue;
                }
            }
            prev = Some(k.idx);
            new_lits.extend_from_slice(c);
            new_starts.push(new_lits.len() as u32);
            new_prov.push(k.prov);
        }
        self.lits = new_lits;
        self.starts = new_starts;
        self.provenance = new_prov;
    }

    /// Step 5. Clauses are already sorted by ascending length and free of duplicates.
    fn remove_subsumed(&mut self, stats: &mut NormalizeStats) {
        let n = self.len();
        if n < 2 {
            return;
        }
        if self.clause(0).is_empty() {
            // The empty clause (true everywhere) is a subset of every clause.
            stats.subsumed += n - 1;
            self.lits.clear();
            self.starts.truncate(2);
            self.provenance.truncate(1);
            return;
        }
        // Occurrence lists as CSR over literal codes; each list ascends by clause index. Clauses
        // of the minimum length cannot be supersets of anything, so they are left out. Entries
        // carry the clause signature so that a scan rejects most candidates without touching
        // the clause.
        #[derive(Copy, Clone)]
        struct Occ {
            sig: u64,
            clause: u32,
        }
        let min_len = self.clause(0).len();
        let first_candidate = (0..n)
            .find(|&c| self.clause(c).len() > min_len)
            .unwrap_or(n);
        if first_candidate == n {
            return;
        }
        let candidate_lits = &self.lits[self.starts[first_candidate] as usize..];
        let max_code = self.lits.iter().map(|l| l.raw()).max().unwrap_or(0) as usize;
        let mut occ_start = vec![0u32; max_code + 2];
        for l in candidate_lits {
            occ_start[l.raw() as usize + 1] += 1;
        }
        for i in 0..=max_code {
            occ_start[i + 1] += occ_start[i];
        }
        let mut fill = occ_start.clone();
        let mut occ = vec![Occ { sig: 0, clause: 0 }; candidate_lits.len()];
        for c in first_candidate..n {
            let lits = self.clause(c);
            let sig = signature(lits);
            for l in lits {
                let slot = &mut fill[l.raw() as usize];
                occ[*slot as usize] = Occ {
                    sig,
                    clause: c as u32,
                };
                *slot += 1;
            }
        }
        drop(fill);
        let mut removed = vec![false; n];
        // Clauses are sorted by length and free of duplicates, so the supersets of clause `c`
        // are strictly longer and start at the first index whose clause is longer than `c`.
        // `longer_from` tracks that index; clauses of the maximum length are never scanned.
        let len_of = |c: usize| (self.starts[c + 1] - self.starts[c]) as usize;
        let mut longer_from = 0usize;

        for c in 0..n {
            while longer_from < n && len_of(longer_from) <= len_of(c) {
                longer_from += 1;
            }
            if longer_from == n {
                break;
            }
            // A removed clause is a superset of a kept shorter clause, which already removed
            // every superset of this one.
            if removed[c] {
                continue;
            }
            let lits = self.clause(c);
            let rarest = lits
                .iter()
                .min_by_key(|l| occ_start[l.raw() as usize + 1] - occ_start[l.raw() as usize])
                .expect("non-empty clause")
                .raw() as usize;
            let list = &occ[occ_start[rarest] as usize..occ_start[rarest + 1] as usize];
            let from = list.partition_point(|o| (o.clause as usize) < longer_from);
            let sig = signature(lits);
            for o in &list[from..] {
                if sig & !o.sig != 0 {
                    continue;
                }
                let d = o.clause as usize;
                if !removed[d] && is_subset(lits, self.clause(d)) {
                    removed[d] = true;
                    stats.subsumed += 1;
                }
            }
        }

        // Compact.
        let mut w = 0usize;
        let mut kept = 0usize;
        let mut next = 0usize; // original start of clause `c` (see `clean_clauses`)
        for (c, &gone) in removed.iter().enumerate() {
            let e = self.starts[c + 1] as usize;
            let s = std::mem::replace(&mut next, e);
            if gone {
                continue;
            }
            self.lits.copy_within(s..e, w);
            w += e - s;
            self.provenance[kept] = self.provenance[c];
            kept += 1;
            self.starts[kept] = w as u32;
        }
        self.lits.truncate(w);
        self.starts.truncate(kept + 1);
        self.provenance.truncate(kept);
    }
}

/// An index over the clauses of a [`ClauseDb`] for one question: is a given cube a superset of
/// some clause (is it subsumed by the database)?
///
/// Each clause is stored once, sorted and without repeated literals, in the bucket of its least
/// frequent literal over the whole database (the smallest literal on ties), so that buckets stay
/// small. A clause can only be a subset of a cube that contains its bucket's literal, so a
/// query scans the buckets of the cube's literals and nothing else: the answer is exact in both
/// directions. Entries carry the 64-bit signature used by [`ClauseDb::normalize`], which rejects
/// most candidates without touching their literals.
#[derive(Clone, Debug, Default)]
pub struct SubsumptionIndex {
    /// Literals of all indexed clauses, sorted and deduplicated per clause.
    lits: Vec<Lit>,
    /// `bucket_start[code]..bucket_start[code + 1]` is the bucket of the literal with raw value
    /// `code` in `entries`.
    bucket_start: Vec<u32>,
    entries: Vec<IndexEntry>,
    /// The database holds the empty clause, a subset of every cube.
    has_empty: bool,
    clauses: usize,
}

#[derive(Copy, Clone, Debug)]
struct IndexEntry {
    sig: u64,
    start: u32,
    end: u32,
}

impl SubsumptionIndex {
    /// Indexes every clause of `db`.
    pub fn new(db: &ClauseDb) -> SubsumptionIndex {
        let mut lits: Vec<Lit> = Vec::with_capacity(db.num_lits());
        let mut spans: Vec<(u32, u32)> = Vec::with_capacity(db.len());
        let mut has_empty = false;
        for i in 0..db.len() {
            let start = lits.len();
            lits.extend_from_slice(db.clause(i));
            lits[start..].sort_unstable();
            let mut w = start;
            for r in start..lits.len() {
                if w == start || lits[w - 1] != lits[r] {
                    lits[w] = lits[r];
                    w += 1;
                }
            }
            lits.truncate(w);
            if w == start {
                has_empty = true;
            } else {
                spans.push((start as u32, w as u32));
            }
        }
        let max_code = lits
            .iter()
            .map(|l| l.raw())
            .max()
            .map_or(0, |m| m as usize + 1);
        let mut freq = vec![0u32; max_code];
        for l in &lits {
            freq[l.raw() as usize] += 1;
        }
        // The key of a clause: its least frequent literal; `min_by_key` keeps the first, that
        // is the smallest literal, on ties.
        let key = |&(s, e): &(u32, u32)| {
            lits[s as usize..e as usize]
                .iter()
                .min_by_key(|l| freq[l.raw() as usize])
                .expect("non-empty clause")
                .raw() as usize
        };
        let mut bucket_start = vec![0u32; max_code + 1];
        for sp in &spans {
            bucket_start[key(sp) + 1] += 1;
        }
        for c in 0..max_code {
            bucket_start[c + 1] += bucket_start[c];
        }
        let mut fill = bucket_start.clone();
        let mut entries = vec![
            IndexEntry {
                sig: 0,
                start: 0,
                end: 0
            };
            spans.len()
        ];
        for sp in &spans {
            let slot = &mut fill[key(sp)];
            entries[*slot as usize] = IndexEntry {
                sig: signature(&lits[sp.0 as usize..sp.1 as usize]),
                start: sp.0,
                end: sp.1,
            };
            *slot += 1;
        }
        SubsumptionIndex {
            lits,
            bucket_start,
            entries,
            has_empty,
            clauses: db.len(),
        }
    }

    /// Number of clauses indexed.
    pub fn len(&self) -> usize {
        self.clauses
    }

    /// True if no clause is indexed.
    pub fn is_empty(&self) -> bool {
        self.clauses == 0
    }

    /// True if some indexed clause is a subset of `cube`, whose literals must be sorted
    /// ascending (repeats are allowed). Every state of `cube` is then a state of that clause.
    pub fn subsumes(&self, cube: &[Lit]) -> bool {
        debug_assert!(cube.windows(2).all(|w| w[0] <= w[1]), "cube not sorted");
        if self.has_empty {
            return true;
        }
        let sig = signature(cube);
        let mut prev = None;
        for &l in cube {
            if prev == Some(l) {
                continue;
            }
            prev = Some(l);
            let code = l.raw() as usize;
            if code + 1 >= self.bucket_start.len() {
                continue;
            }
            let bucket = &self.entries
                [self.bucket_start[code] as usize..self.bucket_start[code + 1] as usize];
            for e in bucket {
                if e.sig & !sig != 0 {
                    continue;
                }
                if is_subset(&self.lits[e.start as usize..e.end as usize], cube) {
                    return true;
                }
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subset_merge_walk() {
        let s = |v: &[u32]| v.iter().map(|&r| Lit::from_raw(r)).collect::<Vec<_>>();
        assert!(is_subset(&s(&[]), &s(&[1])));
        assert!(is_subset(&s(&[1, 5]), &s(&[0, 1, 3, 5])));
        assert!(!is_subset(&s(&[1, 4]), &s(&[0, 1, 3, 5])));
        assert!(!is_subset(&s(&[6]), &s(&[0, 1, 3, 5])));
        assert!(is_subset(&s(&[0, 1, 3, 5]), &s(&[0, 1, 3, 5])));
    }

    #[test]
    fn lit_encoding() {
        let p = Lit::pos(7);
        let n = Lit::neg(7);
        assert_eq!(p.raw(), 14);
        assert_eq!(n.raw(), 15);
        assert!(p.is_positive() && n.is_negative());
        assert_eq!(p.negated(), n);
        assert_eq!(n.update(), 7);
        assert!(p < n && n < Lit::pos(8));
    }
}
