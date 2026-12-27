//! The A-B rules as an SMT-LIB 2 script (design.md, section 5), for checking the built-in
//! search with any external solver.

use std::io::{self, Write};

use crate::clause::{ClauseDb, UpdateId};
use crate::synth::contradictory;

/// Writes the A-B rules of `db` as an order problem, the formula of the paper's fallback: one
/// integer `x<i>` per update `i` that occurs in a rule (its position in the order), and per
/// rule the disjunction of `x_u < x_w` over `u` in `N` and `w` in `P`. The script is
/// satisfiable iff an order of the updates satisfies every A-B rule.
///
/// `name(i)` is written as a comment next to the declaration of `x<i>` (line breaks become
/// spaces). Clauses holding both polarities of one update impose nothing and are skipped. A
/// clause without a negative or without a positive literal, or with an update outside
/// `0..num_updates`, is an error of kind [`io::ErrorKind::InvalidInput`], reported before
/// anything is written. The output is streamed: the script has `sum |N| * |P|` atoms.
pub fn write_smt2<W: Write>(
    db: &ClauseDb,
    num_updates: usize,
    name: &dyn Fn(UpdateId) -> String,
    out: &mut W,
) -> io::Result<()> {
    let n = num_updates;
    let invalid = |msg: String| io::Error::new(io::ErrorKind::InvalidInput, msg);
    let mut mark = vec![u32::MAX; n];
    let mut active = vec![false; db.len()];
    let mut used = vec![false; n];
    for (c, act) in active.iter_mut().enumerate() {
        let lits = db.clause(c);
        if let Some(l) = lits.iter().find(|l| l.update() as usize >= n) {
            return Err(invalid(format!(
                "clause {c} names update {}, which does not exist",
                l.update()
            )));
        }
        if !(lits.iter().any(|l| l.is_positive()) && lits.iter().any(|l| l.is_negative())) {
            return Err(invalid(format!(
                "clause {c} lacks a positive or a negative literal"
            )));
        }
        if !contradictory(lits, c as u32, &mut mark) {
            *act = true;
            for l in lits {
                used[l.update() as usize] = true;
            }
        }
    }
    let declared = used.iter().filter(|&&u| u).count();
    let rules = active.iter().filter(|&&a| a).count();
    writeln!(
        out,
        "; A-B rules as an order problem: x<i> is the position of update i in the order,"
    )?;
    writeln!(
        out,
        "; and each rule asks that some update of N comes before some update of P."
    )?;
    writeln!(out, "; updates declared: {declared}")?;
    writeln!(out, "; rules: {rules}")?;
    writeln!(out, "(set-logic QF_IDL)")?;
    for (i, _) in used.iter().enumerate().filter(|(_, &u)| u) {
        let label: String = name(i as UpdateId)
            .chars()
            .map(|ch| if ch == '\n' || ch == '\r' { ' ' } else { ch })
            .collect();
        writeln!(out, "(declare-const x{i} Int) ; {label}")?;
    }
    let mut negs: Vec<u32> = Vec::new();
    let mut poss: Vec<u32> = Vec::new();
    for c in (0..db.len()).filter(|&c| active[c]) {
        negs.clear();
        poss.clear();
        for l in db.clause(c) {
            if l.is_negative() {
                negs.push(l.update());
            } else {
                poss.push(l.update());
            }
        }
        negs.sort_unstable();
        negs.dedup();
        poss.sort_unstable();
        poss.dedup();
        if negs.len() * poss.len() == 1 {
            writeln!(out, "(assert (< x{} x{}))", negs[0], poss[0])?;
            continue;
        }
        write!(out, "(assert (or")?;
        for &u in &negs {
            for &w in &poss {
                write!(out, " (< x{u} x{w})")?;
            }
        }
        writeln!(out, "))")?;
    }
    writeln!(out, "(check-sat)")?;
    Ok(())
}
