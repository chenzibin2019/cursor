//! The kernel against a truth-table reference.
//!
//! The kernel puts newer (larger) variables on top. Points are numbered to match: point `p`
//! gives variable `i` the value `(p >> i) & 1`, so the top variable of a table over `n` variables,
//! `n - 1`, is the most significant bit and its cofactors are the two halves of the table.

use cursor_bdd::{Bdd, CoverGc, CoverStop, Lit, Manager, OrderScratch, Var};

/// A small deterministic PRNG (SplitMix64), enough for test inputs.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn bool(&mut self) -> bool {
        self.next() & 1 == 1
    }
}

type Table = Vec<bool>;

fn var_value(_n: u32, p: usize, v: Var) -> bool {
    (p >> v) & 1 == 1
}

fn new_manager(n: u32) -> Manager {
    let mut m = Manager::new();
    for _ in 0..n {
        m.new_var();
    }
    m
}

/// Build the BDD of a truth table by Shannon expansion through the public operations.
fn from_table(m: &mut Manager, t: &[bool]) -> Bdd {
    if t.len() == 1 {
        return if t[0] { Bdd::TRUE } else { Bdd::FALSE };
    }
    let var = t.len().trailing_zeros() - 1;
    let (lo, hi) = t.split_at(t.len() / 2);
    let lo = from_table(m, lo);
    let hi = from_table(m, hi);
    let x = m.lit(var, true);
    m.ite(x, hi, lo)
}

/// Build the BDD of a truth table as a sum of minterms (a second, independent route).
fn from_minterms(m: &mut Manager, n: u32, t: &[bool]) -> Bdd {
    let mut f = Bdd::FALSE;
    for (p, &bit) in t.iter().enumerate() {
        if bit {
            let mut cube = Bdd::TRUE;
            for v in 0..n {
                let l = m.lit(v, var_value(n, p, v));
                cube = m.and(cube, l);
            }
            f = m.or(f, cube);
        }
    }
    f
}

fn to_table(m: &Manager, n: u32, f: Bdd) -> Table {
    (0..1usize << n)
        .map(|p| m.eval(f, |v| var_value(n, p, v)))
        .collect()
}

fn table_of_index(n: u32, bits: u64) -> Table {
    (0..1usize << n).map(|p| (bits >> p) & 1 == 1).collect()
}

fn cube_bdd(m: &mut Manager, cube: &[Lit]) -> Bdd {
    let mut c = Bdd::TRUE;
    for l in cube {
        let x = m.lit(l.var, l.positive);
        c = m.and(c, x);
    }
    c
}

#[test]
fn constants_and_negation() {
    assert!(Bdd::TRUE.is_true() && Bdd::TRUE.is_const() && !Bdd::TRUE.is_false());
    assert!(Bdd::FALSE.is_false() && Bdd::FALSE.is_const() && !Bdd::FALSE.is_true());
    assert_eq!(!Bdd::TRUE, Bdd::FALSE);
    assert_eq!(Bdd::TRUE.raw(), 0);
    assert_eq!(Bdd::FALSE.raw(), 1);
    let mut m = new_manager(2);
    let x = m.lit(0, true);
    assert!(!x.is_const());
    assert_eq!(!!x, x);
    assert_eq!(m.lit(0, false), !x);
    assert_eq!(m.num_nodes(), 2);
    assert_eq!(m.node_count(x), 2);
    assert_eq!(m.node_count(Bdd::TRUE), 1);
    assert_eq!(m.support(x), vec![0]);
    assert!(m.support(Bdd::FALSE).is_empty());
}

#[test]
fn all_functions_of_three_variables() {
    const N: u32 = 3;
    let mut m = new_manager(N);
    let tables: Vec<Table> = (0..256).map(|b| table_of_index(N, b)).collect();
    let fs: Vec<Bdd> = tables.iter().map(|t| from_table(&mut m, t)).collect();

    // Canonicity: two independent constructions agree, and distinct functions get distinct
    // handles.
    for (t, &f) in tables.iter().zip(&fs) {
        assert_eq!(to_table(&m, N, f), *t);
        assert_eq!(from_minterms(&mut m, N, t), f);
    }
    let mut raw: Vec<u32> = fs.iter().map(|f| f.raw()).collect();
    raw.sort_unstable();
    raw.dedup();
    assert_eq!(raw.len(), 256);
    // Every node is a function that depends on its top variable, one per complement pair:
    // the terminal, 2/2 at level 2, (16 - 4)/2 at level 1, (256 - 16)/2 at level 0.
    assert_eq!(m.num_nodes(), 1 + 1 + 6 + 120);

    for (i, &f) in fs.iter().enumerate() {
        let tf = &tables[i];
        assert_eq!(fs[255 - i], !f, "negation is complement");
        for (j, &g) in fs.iter().enumerate() {
            let tg = &tables[j];
            let and = m.and(f, g);
            let or = m.or(f, g);
            let and_not = m.and_not(f, g);
            let xor = m.xor(f, g);
            let expect: Table = (0..8).map(|p| tf[p] && tg[p]).collect();
            assert_eq!(to_table(&m, N, and), expect);
            assert_eq!(and, fs[i & j]);
            assert_eq!(or, fs[i | j]);
            assert_eq!(and_not, fs[i & !j & 255]);
            assert_eq!(xor, fs[i ^ j]);
            assert_eq!(m.intersects(f, g), i & j != 0);
        }
        for v in 0..N {
            for value in [false, true] {
                let r = m.restrict(f, v, value);
                let expect: Table = (0..8)
                    .map(|p| {
                        let q = if value { p | (1 << v) } else { p & !(1 << v) };
                        tf[q]
                    })
                    .collect();
                assert_eq!(to_table(&m, N, r), expect);
            }
        }
        assert_eq!(m.eval_uniform(f, false), tf[0]);
        assert_eq!(m.eval_uniform(f, true), tf[7]);
        let support: Vec<Var> = (0..N)
            .filter(|&v| {
                (0..8).any(|p| {
                    let bit = 1 << v;
                    tf[p] != tf[p ^ bit]
                })
            })
            .collect();
        assert_eq!(m.support(f), support);
    }

    // ite over all triples is 16M cases; take a random sample.
    let mut rng = Rng(7);
    for _ in 0..20_000 {
        let (i, j, k) = (
            rng.below(256) as usize,
            rng.below(256) as usize,
            rng.below(256) as usize,
        );
        let r = m.ite(fs[i], fs[j], fs[k]);
        assert_eq!(r, fs[(i & j) | (!i & k & 255)]);
    }

    // Parity of three variables: one node per level with complement edges.
    let parity = fs[0b1001_0110];
    assert_eq!(m.node_count(parity), 4);
}

/// Random expression over `n` variables, evaluated both as a BDD and as a truth table.
fn random_expr(m: &mut Manager, rng: &mut Rng, n: u32, depth: u32) -> (Bdd, Table) {
    if depth == 0 || rng.below(5) == 0 {
        let v = rng.below(u64::from(n)) as Var;
        let pos = rng.bool();
        let t = (0..1usize << n)
            .map(|p| var_value(n, p, v) == pos)
            .collect();
        return (m.lit(v, pos), t);
    }
    let (f, tf) = random_expr(m, rng, n, depth - 1);
    let (g, tg) = random_expr(m, rng, n, depth - 1);
    let zip = |op: fn(bool, bool) -> bool| -> Table {
        tf.iter().zip(&tg).map(|(&a, &b)| op(a, b)).collect()
    };
    match rng.below(7) {
        0 => (m.and(f, g), zip(|a, b| a && b)),
        1 => (m.or(f, g), zip(|a, b| a || b)),
        2 => (m.and_not(f, g), zip(|a, b| a && !b)),
        3 => (m.xor(f, g), zip(|a, b| a != b)),
        4 => (!f, tf.iter().map(|&a| !a).collect()),
        5 => {
            let (h, th) = random_expr(m, rng, n, depth - 1);
            let t = (0..tf.len())
                .map(|p| if tf[p] { tg[p] } else { th[p] })
                .collect();
            (m.ite(f, g, h), t)
        }
        _ => {
            let v = rng.below(u64::from(n)) as Var;
            let value = rng.bool();
            let bit = 1 << v;
            let t = (0..tf.len())
                .map(|p| tf[if value { p | bit } else { p & !bit }])
                .collect();
            (m.restrict(f, v, value), t)
        }
    }
}

#[test]
fn random_expressions_up_to_sixteen_variables() {
    let mut rng = Rng(42);
    let mut m = Manager::new();
    for round in 0..60 {
        let n = 1 + (round % 16) as u32;
        m.reset();
        for _ in 0..n {
            m.new_var();
        }
        for _ in 0..4 {
            let (f, t) = random_expr(&mut m, &mut rng, n, 7);
            assert_eq!(to_table(&m, n, f), t);
            // Canonicity: the same function built by Shannon expansion has the same handle.
            assert_eq!(from_table(&mut m, &t), f);
            assert_eq!(m.eval_uniform(f, false), t[0]);
            assert_eq!(m.eval_uniform(f, true), t[t.len() - 1]);
            let support = m.support(f);
            for v in 0..n {
                let bit = 1 << v;
                let depends = (0..t.len()).any(|p| t[p] != t[p ^ bit]);
                assert_eq!(support.contains(&v), depends);
            }
        }
    }
}

/// Check the four `isop` properties for `f`; returns the number of cubes.
fn check_isop(m: &mut Manager, f: Bdd) -> usize {
    let mut cubes: Vec<Vec<Lit>> = Vec::new();
    let cover = m.isop(f, |c| cubes.push(c.to_vec()));
    assert_eq!(cover, f, "returned cover equals f");
    if f.is_false() {
        assert!(cubes.is_empty());
    }
    if f.is_true() {
        assert_eq!(cubes, vec![Vec::<Lit>::new()]);
    }
    let cube_fs: Vec<Bdd> = cubes.iter().map(|c| cube_bdd(m, c)).collect();
    let mut union = Bdd::FALSE;
    for &c in &cube_fs {
        union = m.or(union, c);
    }
    assert_eq!(union, f, "emitted cubes cover exactly f");
    for (cube, &c) in cubes.iter().zip(&cube_fs) {
        assert!(
            cube.windows(2).all(|w| w[0].var > w[1].var),
            "literals in descending variable index"
        );
        assert!(m.and_not(c, f).is_false(), "cube implies f");
        for drop in 0..cube.len() {
            let mut shorter = cube.clone();
            shorter.remove(drop);
            let s = cube_bdd(m, &shorter);
            assert!(!m.and_not(s, f).is_false(), "cube is prime");
        }
    }
    // Irredundant: the union of all cubes but one misses part of f.
    let k = cube_fs.len();
    let mut prefix = vec![Bdd::FALSE; k + 1];
    for i in 0..k {
        prefix[i + 1] = m.or(prefix[i], cube_fs[i]);
    }
    let mut suffix = Bdd::FALSE;
    for i in (0..k).rev() {
        let others = m.or(prefix[i], suffix);
        assert_ne!(others, f, "cube {i} is redundant");
        suffix = m.or(suffix, cube_fs[i]);
    }
    k
}

#[test]
fn isop_all_functions_of_four_variables() {
    const N: u32 = 4;
    let mut m = Manager::new();
    let mut total = 0;
    for bits in 0..1u64 << 16 {
        if bits % 512 == 0 {
            m.reset();
            for _ in 0..N {
                m.new_var();
            }
        }
        let t = table_of_index(N, bits);
        let f = from_table(&mut m, &t);
        total += check_isop(&mut m, f);
    }
    assert!(total > 65_536);
}

#[test]
fn isop_random_functions_up_to_twelve_variables() {
    let mut rng = Rng(9);
    let mut m = Manager::new();
    for round in 0..40 {
        let n = 5 + (round % 8) as u32;
        m.reset();
        for _ in 0..n {
            m.new_var();
        }
        // Vary the density so that both sparse and dense functions appear.
        let density = 1 + rng.below(7);
        let t: Table = (0..1usize << n).map(|_| rng.below(8) < density).collect();
        let f = from_table(&mut m, &t);
        check_isop(&mut m, f);
        // A structured function as well: a random expression.
        let (g, _) = random_expr(&mut m, &mut rng, n, 6);
        check_isop(&mut m, g);
    }
}

#[test]
fn gc_keeps_truth_tables() {
    const N: u32 = 10;
    let mut rng = Rng(5);
    let mut m = new_manager(N);
    let mut kept: Vec<(Bdd, Table)> = Vec::new();
    for i in 0..40 {
        let (f, t) = random_expr(&mut m, &mut rng, N, 6);
        if i % 4 == 0 {
            kept.push((f, t));
        }
    }
    let before = m.num_nodes();
    let mut handles: Vec<Bdd> = kept.iter().map(|(f, _)| *f).collect();
    handles.push(Bdd::TRUE);
    handles.push(Bdd::FALSE);
    m.gc(&mut |visit| {
        for h in handles.iter_mut() {
            visit(h);
        }
    });
    assert!(m.num_nodes() <= before);
    assert_eq!(handles[handles.len() - 2], Bdd::TRUE);
    assert_eq!(handles[handles.len() - 1], Bdd::FALSE);
    for (h, (_, t)) in handles.iter().zip(&kept) {
        assert_eq!(to_table(&m, N, *h), *t);
        // The rebuilt unique table still hash-conses: rebuilding gives the same handle.
        assert_eq!(from_table(&mut m, t), *h);
        assert_eq!(m.and(*h, !*h), Bdd::FALSE);
    }
    // A gc with no roots leaves only the terminal.
    m.gc(&mut |_| {});
    assert_eq!(m.num_nodes(), 1);
    assert_eq!(m.stats().gcs, 2);
}

/// A fixed script of operations; returns every handle produced.
fn script(m: &mut Manager) -> Vec<u32> {
    let mut rng = Rng(99);
    for _ in 0..12 {
        m.new_var();
    }
    let mut out = Vec::new();
    for _ in 0..30 {
        let (f, _) = random_expr(m, &mut rng, 12, 6);
        out.push(f.raw());
    }
    out.push(m.num_nodes() as u32);
    out
}

#[test]
fn reset_manager_behaves_like_new() {
    let fresh = script(&mut Manager::new());
    let mut m = Manager::new();
    // Grow the tables well past their defaults first.
    let mut rng = Rng(1);
    for _ in 0..16 {
        m.new_var();
    }
    for _ in 0..200 {
        random_expr(&mut m, &mut rng, 16, 9);
    }
    assert!(m.num_nodes() > 10_000, "{}", m.num_nodes());
    m.reset();
    assert_eq!(m.num_nodes(), 1);
    assert_eq!(m.num_vars(), 0);
    assert_eq!(script(&mut m), fresh);
    m.reset();
    assert_eq!(script(&mut m), fresh);
    let s = m.stats();
    assert_eq!(s.resets, 2);
    assert!(s.peak_nodes > 10_000);
    assert!(s.cache_hits <= s.cache_lookups);
}

#[test]
fn new_var_keeps_existing_nodes() {
    let mut m = new_manager(2);
    let a = m.lit(0, true);
    let b = m.lit(1, true);
    let f = m.and(a, b);
    let c = m.new_var();
    assert_eq!(c, 2);
    let x = m.lit(c, true);
    let g = m.or(f, x);
    assert!(m.eval(g, |v| v == 2));
    assert!(m.eval(g, |v| v < 2));
    assert!(!m.eval(g, |v| v == 0));
    assert_eq!(m.support(g), vec![0, 1, 2]);
    assert_eq!(m.and(g, f), f);
}

/// A task of `n` random 16-variable functions built from truth tables.
fn table_task(m: &mut Manager, seed: u64, n: usize) {
    let mut rng = Rng(seed);
    for _ in 0..16 {
        m.new_var();
    }
    for _ in 0..n {
        let t: Table = (0..1usize << 16).map(|_| rng.bool()).collect();
        from_table(m, &t);
    }
}

/// Tiny script: a few literals and conjunctions.
fn tiny_script(m: &mut Manager) -> Vec<u32> {
    let vars: Vec<Var> = (0..4).map(|_| m.new_var()).collect();
    let a = m.lit(vars[0], true);
    let b = m.lit(vars[3], false);
    let c = m.or(a, b);
    let d = m.and_not(c, a);
    vec![a.raw(), b.raw(), c.raw(), d.raw(), m.num_nodes() as u32]
}

#[test]
fn reset_after_tasks_of_every_size() {
    let fresh_tiny = tiny_script(&mut Manager::new());
    let fresh = script(&mut Manager::new());
    let mut m = Manager::new();
    // Very large task (tables replaced by default ones), medium task (tables kept and cleared
    // in full), tiny task (tables kept, cleared slot by slot), in every order.
    for (seed, size) in [(1, 20), (2, 2), (3, 0), (4, 2), (5, 20), (6, 0)] {
        table_task(&mut m, seed, size);
        m.reset();
        assert_eq!(tiny_script(&mut m), fresh_tiny);
        m.reset();
        assert_eq!(script(&mut m), fresh);
        m.reset();
    }
    assert!(m.stats().peak_nodes > 60_000, "{}", m.stats().peak_nodes);
}

#[test]
fn new_variables_go_on_top() {
    let mut m = Manager::new();
    let a = m.new_var();
    let b = m.new_var();
    assert_eq!((a, b), (0, 1));
    let la = m.lit(a, true);
    let lb = m.lit(b, true);
    let ab = m.and(la, lb);
    assert_eq!(m.top_var(ab), Some(b));
    assert_eq!(m.top_var(la), Some(a));
    assert_eq!(m.top_var(Bdd::TRUE), None);

    // A non-trivial guard over the existing variables.
    let c = m.new_var();
    let lc = m.lit(c, false);
    let f = m.or(ab, lc);
    let f = m.xor(f, la);
    assert!(m.node_count(f) > 3);
    // Conjunction with a brand-new variable is one new node on top (plus the literal itself).
    let fresh = m.new_var();
    let x = m.lit(fresh, true);
    let before = m.num_nodes();
    let g = m.and(f, x);
    assert_eq!(m.num_nodes(), before + 1);
    assert_eq!(m.top_var(g), Some(fresh));
    assert_eq!(m.cofactors(g, fresh), (Bdd::FALSE, f));
    // The same through `mk` and `ite`: no further nodes.
    assert_eq!(m.mk(fresh, Bdd::FALSE, f), g);
    assert_eq!(m.ite(x, f, Bdd::FALSE), g);
    assert_eq!(m.num_nodes(), before + 1);

    // isop emits literals root first: descending variable index.
    let mut cubes = Vec::new();
    m.isop(ab, |cube| cubes.push(cube.to_vec()));
    assert_eq!(
        cubes,
        vec![vec![
            Lit {
                var: b,
                positive: true
            },
            Lit {
                var: a,
                positive: true
            }
        ]]
    );
}

/// The random expressions of a fixed seed over 12 variables; returns each handle with its table.
fn limited_script(m: &mut Manager) -> Vec<(Bdd, Table)> {
    let mut rng = Rng(77);
    for _ in 0..12 {
        m.new_var();
    }
    (0..60).map(|_| random_expr(m, &mut rng, 12, 7)).collect()
}

#[test]
fn node_limit_overflows_and_reset_recovers() {
    // Reference: the same script without a limit.
    let mut free = Manager::new();
    let reference = limited_script(&mut free);
    for (f, t) in &reference {
        assert_eq!(to_table(&free, 12, *f), *t);
    }
    let needed = free.num_nodes();
    assert!(needed > 2_000, "{needed}");

    let limit = needed / 4;
    let mut m = Manager::new();
    m.set_node_limit(Some(limit));
    assert_eq!(m.node_limit(), Some(limit));
    assert!(!m.overflowed());
    // Handles made before the overflow, to collect with afterwards.
    let mut early = Vec::new();
    let mut rng = Rng(77);
    for _ in 0..12 {
        m.new_var();
    }
    for _ in 0..60 {
        let (f, _) = random_expr(&mut m, &mut rng, 12, 7);
        assert!(m.num_nodes() <= limit);
        if !m.overflowed() {
            early.push(f);
        }
    }
    assert!(m.overflowed());
    assert_eq!(m.num_nodes(), limit);
    // Operations in the overflow state return and create nothing.
    let x = m.lit(11, true);
    let y = m.and(x, early[0]);
    let z = m.restrict(y, 3, true);
    let mut cubes = 0;
    m.isop(z, |_| cubes += 1);
    assert_eq!(cubes, 0);
    assert_eq!(m.num_nodes(), limit);
    // Collecting in the overflow state does not panic and keeps the state.
    m.gc(&mut |visit| {
        for h in early.iter_mut() {
            visit(h);
        }
    });
    assert!(m.overflowed());
    assert!(m.num_nodes() <= limit);

    // After a reset, under a limit large enough, the functions are the reference ones.
    m.reset();
    assert!(!m.overflowed());
    assert_eq!(m.node_limit(), Some(limit));
    m.set_node_limit(Some(needed));
    let again = limited_script(&mut m);
    assert!(!m.overflowed());
    assert_eq!(m.num_nodes(), needed);
    for ((f, t), (g, _)) in again.iter().zip(&reference) {
        assert_eq!(to_table(&m, 12, *f), *t);
        assert_eq!(to_table(&m, 12, *f), to_table(&free, 12, *g));
        assert_eq!(f, g);
    }
    m.set_node_limit(None);
    assert_eq!(m.node_limit(), None);
}

/// Collect at nearly every call of the bounded extraction.
const EAGER: CoverGc = CoverGc { min: 0, grow: 1 };

thread_local! {
    /// The buffers of `import_with` in `import_checked`, reused across calls.
    static IMPORT_SCRATCH: std::cell::RefCell<OrderScratch> =
        std::cell::RefCell::new(OrderScratch::new());
}

/// Imports `f` of `src` into the empty `dst` and checks the copy; returns its handle. Imports
/// it with `import_with` first and checks that `import` gives the same handle and nodes.
fn import_checked(src: &Manager, dst: &mut Manager, n: u32, f: Bdd) -> Bdd {
    dst.reset();
    let h = IMPORT_SCRATCH.with(|s| dst.import_with(src, f, &mut s.borrow_mut()));
    let nodes = dst.num_nodes();
    dst.reset();
    let g = dst.import(src, f);
    assert_eq!(g, h, "import_with gives the handle of import");
    assert_eq!(dst.num_nodes(), nodes);
    assert!(dst.num_vars() >= src.num_vars());
    assert_eq!(dst.num_nodes(), src.node_count(f), "exactly the nodes of f");
    assert_eq!(dst.node_count(g), src.node_count(f));
    assert_eq!(to_table(dst, n, g), to_table(src, n, f));
    g
}

/// `isop_bounded` after `import`, with eager collections, against `isop` in the source manager.
fn check_bounded(src: &mut Manager, dst: &mut Manager, n: u32, f: Bdd) {
    let mut expected: Vec<Vec<Lit>> = Vec::new();
    src.isop(f, |c| expected.push(c.to_vec()));
    let k = expected.len();
    let g = import_checked(src, dst, n, f);
    let mut got: Vec<Vec<Lit>> = Vec::new();
    let r = dst.isop_bounded_with(g, k, usize::MAX, EAGER, |c| got.push(c.to_vec()));
    assert_eq!(r, Ok(k));
    assert_eq!(got, expected);
    if k > 0 {
        let g = import_checked(src, dst, n, f);
        got.clear();
        let r = dst.isop_bounded_with(g, k - 1, usize::MAX, EAGER, |c| got.push(c.to_vec()));
        assert_eq!(r, Err(CoverStop::TooManyCubes));
        assert_eq!(got[..], expected[..k - 1]);
    }
}

#[test]
fn bounded_isop_all_functions_of_four_variables() {
    const N: u32 = 4;
    let mut m = Manager::new();
    let mut d = Manager::new();
    for bits in 0..1u64 << 16 {
        if bits % 512 == 0 {
            m.reset();
            for _ in 0..N {
                m.new_var();
            }
        }
        let t = table_of_index(N, bits);
        let f = from_table(&mut m, &t);
        check_bounded(&mut m, &mut d, N, f);
    }
    assert!(d.stats().gcs > 65_536, "{}", d.stats().gcs);
}

#[test]
fn bounded_isop_random_functions_up_to_twelve_variables() {
    let mut rng = Rng(19);
    let mut m = Manager::new();
    let mut d = Manager::new();
    for round in 0..40 {
        let n = 5 + (round % 8) as u32;
        m.reset();
        for _ in 0..n {
            m.new_var();
        }
        let density = 1 + rng.below(7);
        let t: Table = (0..1usize << n).map(|_| rng.below(8) < density).collect();
        let f = from_table(&mut m, &t);
        check_bounded(&mut m, &mut d, n, f);
        let (g, _) = random_expr(&mut m, &mut rng, n, 6);
        check_bounded(&mut m, &mut d, n, g);
    }
    // The default rule gives the same cubes.
    m.reset();
    for _ in 0..12 {
        m.new_var();
    }
    let t: Table = (0..1usize << 12).map(|_| rng.below(4) == 0).collect();
    let f = from_table(&mut m, &t);
    let mut expected = Vec::new();
    m.isop(f, |c| expected.push(c.to_vec()));
    let g = import_checked(&m, &mut d, 12, f);
    let mut got = Vec::new();
    let r = d.isop_bounded(g, usize::MAX, usize::MAX, |c| got.push(c.to_vec()));
    assert_eq!(r, Ok(expected.len()));
    assert_eq!(got, expected);
}

#[test]
fn bounded_isop_too_many_nodes() {
    let mut rng = Rng(23);
    let mut m = new_manager(12);
    let t: Table = (0..1usize << 12).map(|_| rng.bool()).collect();
    let f = from_table(&mut m, &t);
    let size = m.node_count(f);
    assert!(size > 500, "{size}");
    let mut d = Manager::new();
    // The function alone takes more than the budget.
    let g = import_checked(&m, &mut d, 12, f);
    let r = d.isop_bounded(g, usize::MAX, size / 2, |_| {});
    assert_eq!(r, Err(CoverStop::TooManyNodes));
    // The node limit of the manager stops it as well.
    d.set_node_limit(Some(size + 10));
    let g = import_checked(&m, &mut d, 12, f);
    let r = d.isop_bounded(g, usize::MAX, usize::MAX, |_| {});
    assert_eq!(r, Err(CoverStop::TooManyNodes));
    assert!(d.overflowed());
    assert!(d.num_nodes() <= size + 10);
    // A reset leaves the overflow state, and a sufficient budget succeeds.
    d.set_node_limit(None);
    let g = import_checked(&m, &mut d, 12, f);
    assert!(!d.overflowed());
    let mut expected = 0;
    m.isop(f, |_| expected += 1);
    assert_eq!(
        d.isop_bounded(g, usize::MAX, 8 * size, |_| {}),
        Ok(expected)
    );
}

#[test]
fn import_constants_and_shared_nodes() {
    let mut m = new_manager(5);
    let mut d = Manager::new();
    assert_eq!(d.import(&m, Bdd::TRUE), Bdd::TRUE);
    assert_eq!(d.import(&m, Bdd::FALSE), Bdd::FALSE);
    assert_eq!(d.num_vars(), 5);
    assert_eq!(d.num_nodes(), 1);
    let a = m.lit(0, true);
    let b = m.lit(4, false);
    let f = m.xor(a, b);
    let g = m.or(f, b);
    // Importing a function again, or its complement, creates no node.
    let f2 = d.import(&m, f);
    let n = d.num_nodes();
    assert_eq!(d.import(&m, f), f2);
    assert_eq!(d.import(&m, !f), !f2);
    assert_eq!(d.num_nodes(), n);
    let g2 = d.import(&m, !g);
    assert_eq!(to_table(&d, 5, f2), to_table(&m, 5, f));
    assert_eq!(to_table(&d, 5, g2), to_table(&m, 5, !g));
    // Canonical: rebuilding by operations gives the same handles.
    let a2 = d.lit(0, true);
    let b2 = d.lit(4, false);
    assert_eq!(d.xor(a2, b2), f2);
}

/// The weights of `Manager::var_weights` from their definition, by brute force: the path of
/// every assignment is followed from the root through the public cofactors, counting how many
/// paths pass each node (`reach`), and the densities of the cofactors are counted over all
/// points of their truth tables. Indexed by variable; `None` for a variable labelling no node.
fn weights_by_definition(m: &Manager, n: u32, f: Bdd) -> Vec<Option<f64>> {
    let points = 1usize << n;
    // Node (as the smaller of its two handles) -> paths through it.
    let mut reach: std::collections::BTreeMap<u32, usize> = std::collections::BTreeMap::new();
    for p in 0..points {
        let mut g = f;
        while let Some(x) = m.top_var(g) {
            *reach.entry(g.raw() & !1).or_default() += 1;
            let (g0, g1) = m.cofactors(g, x);
            g = if var_value(n, p, x) { g1 } else { g0 };
        }
    }
    let density = |g: Bdd| to_table(m, n, g).iter().filter(|&&b| b).count() as f64 / points as f64;
    let mut w: Vec<Option<f64>> = vec![None; n as usize];
    for (&raw, &count) in &reach {
        // Rebuild a handle of the node: f's sub-handles share the node index; find one.
        let mut g = None;
        for p in 0..points {
            let mut h = f;
            while let Some(x) = m.top_var(h) {
                if h.raw() & !1 == raw {
                    g = Some(h);
                    break;
                }
                let (h0, h1) = m.cofactors(h, x);
                h = if var_value(n, p, x) { h1 } else { h0 };
            }
            if g.is_some() {
                break;
            }
        }
        let g = g.unwrap();
        let x = m.top_var(g).unwrap();
        let (g0, g1) = m.cofactors(g, x);
        let term = count as f64 / points as f64 * (density(g1) - density(g0)).abs();
        let e = w[x as usize].get_or_insert(0.0);
        *e += term;
    }
    w
}

/// Exact influence of every variable: the fraction of points at which flipping it changes `t`.
fn influences(n: u32, t: &[bool]) -> Vec<f64> {
    (0..n)
        .map(|v| {
            let bit = 1 << v;
            (0..t.len()).filter(|&p| t[p] != t[p ^ bit]).count() as f64 / t.len() as f64
        })
        .collect()
}

/// A random monotone function: AND and OR of positive literals.
fn random_monotone(m: &mut Manager, rng: &mut Rng, n: u32, depth: u32) -> Bdd {
    if depth == 0 || rng.below(4) == 0 {
        return m.lit(rng.below(u64::from(n)) as Var, true);
    }
    let f = random_monotone(m, rng, n, depth - 1);
    let g = random_monotone(m, rng, n, depth - 1);
    if rng.bool() {
        m.and(f, g)
    } else {
        m.or(f, g)
    }
}

/// `var_weights` against the definition, below the influence, equal to it on monotone functions.
fn check_weights(m: &Manager, n: u32, f: Bdd, monotone: bool, scratch: &mut OrderScratch) {
    let mut got = Vec::new();
    assert_eq!(m.var_weights(f, scratch, &mut got), m.node_count(f));
    let expected = weights_by_definition(m, n, f);
    let support = m.support(f);
    assert_eq!(
        got.iter().map(|&(x, _)| x).collect::<Vec<_>>(),
        support,
        "one entry per variable of the support, ascending"
    );
    let t = to_table(m, n, f);
    let infl = influences(n, &t);
    for &(x, w) in &got {
        let e = expected[x as usize].expect("a variable of the support labels a node");
        assert!((w - e).abs() <= 1e-12, "x{x}: {w} against {e}");
        assert!(
            w <= infl[x as usize] + 1e-12,
            "x{x}: {w} above {}",
            infl[x as usize]
        );
        if monotone {
            assert!(
                (w - infl[x as usize]).abs() <= 1e-12,
                "x{x}: {w} against {}",
                infl[x as usize]
            );
        }
    }
    for v in 0..n {
        if !support.contains(&v) {
            assert!(expected[v as usize].is_none());
            assert_eq!(infl[v as usize], 0.0);
        }
    }
}

#[test]
fn var_weights_against_the_definition() {
    let mut rng = Rng(31);
    let mut m = Manager::new();
    let mut scratch = OrderScratch::new();
    let mut out = vec![(7, 1.0)];
    assert_eq!(m.var_weights(Bdd::TRUE, &mut scratch, &mut out), 1);
    assert!(out.is_empty());
    let mut strict = 0usize;
    for round in 0..120 {
        let n = 1 + (round % 10) as u32;
        m.reset();
        for _ in 0..n {
            m.new_var();
        }
        let density = 1 + rng.below(7);
        let t: Table = (0..1usize << n).map(|_| rng.below(8) < density).collect();
        let f = from_table(&mut m, &t);
        check_weights(&m, n, f, false, &mut scratch);
        check_weights(&m, n, !f, false, &mut scratch);
        let (g, _) = random_expr(&mut m, &mut rng, n, 6);
        check_weights(&m, n, g, false, &mut scratch);
        let h = random_monotone(&mut m, &mut rng, n, 6);
        check_weights(&m, n, h, true, &mut scratch);
        check_weights(&m, n, !h, true, &mut scratch);
        // Count the cases where the bound is strict, so that the test is not vacuous.
        let mut w = Vec::new();
        m.var_weights(f, &mut scratch, &mut w);
        let infl = influences(n, &t);
        strict += w
            .iter()
            .filter(|&&(x, w)| w + 1e-9 < infl[x as usize])
            .count();
    }
    assert!(strict > 50, "{strict}");
    // Parity: every variable has influence 1; the weight is 0 except for the bottom variable,
    // whose cofactors are constants (above it, both cofactors have density 1/2).
    m.reset();
    let mut p = Bdd::FALSE;
    for _ in 0..6 {
        let v = m.new_var();
        let l = m.lit(v, true);
        p = m.xor(p, l);
    }
    m.var_weights(p, &mut scratch, &mut out);
    let parity: Vec<(Var, f64)> = (0..6)
        .map(|x| (x, if x == 0 { 1.0 } else { 0.0 }))
        .collect();
    assert_eq!(out, parity);
    // Sparse and dense: a cube of 80 literals and its complement have the same weights,
    // 2^-79 each, to full relative precision. Deep in the cube the cofactors of the complement
    // have densities 1 and 1 - 2^-k for k up to 79, which only the fractions of zeros resolve.
    // A cube of positive literals is stored as the sparse function, one of negative literals as
    // the dense one (the then-edge is never complemented), so both sides are exercised.
    for polarity in [0u32, 1, 3] {
        m.reset();
        let mut c = Bdd::TRUE;
        for _ in 0..80 {
            let v = m.new_var();
            let l = m.lit(v, polarity == 0 || (polarity == 3 && !v.is_multiple_of(3)));
            c = m.and(c, l);
        }
        for f in [c, !c] {
            m.var_weights(f, &mut scratch, &mut out);
            assert_eq!(out.len(), 80);
            for &(_, w) in &out {
                assert_eq!(w, 2f64.powi(-79));
            }
        }
    }
}

/// `import_ordered` of `f` (over `n` variables of `src`) under `map` into the reset `dst`:
/// checks the function point by point and the handle against the same function built in
/// `dst` by Shannon expansion; returns the handle.
fn import_ordered_checked(
    src: &Manager,
    dst: &mut Manager,
    n: u32,
    f: Bdd,
    map: &[Var],
    scratch: &mut OrderScratch,
) -> Bdd {
    dst.reset();
    let g = dst
        .import_ordered(src, f, map, usize::MAX, scratch)
        .expect("no bound");
    let top = map.iter().max().map_or(0, |&x| x + 1);
    let support = src.support(f);
    assert!(support.iter().all(|&v| map[v as usize] < dst.num_vars()));
    let t = to_table(src, n, f);
    // The table in the destination's variables, over `top` of them.
    let mut t2 = vec![false; 1 << top];
    for (q, slot) in t2.iter_mut().enumerate() {
        let p = (0..n).fold(0usize, |p, v| p | (((q >> map[v as usize]) & 1) << v));
        *slot = t[p];
        assert_eq!(
            dst.eval(g, |y| (q >> y) & 1 == 1),
            t[p],
            "point {q} of the renamed function"
        );
    }
    let nodes = dst.num_nodes();
    while dst.num_vars() < top {
        dst.new_var();
    }
    assert_eq!(from_table(dst, &t2), g, "canonical");
    assert!(dst.node_count(g) <= nodes);
    g
}

fn permutations(n: usize) -> Vec<Vec<Var>> {
    if n == 0 {
        return vec![Vec::new()];
    }
    let mut out = Vec::new();
    for p in permutations(n - 1) {
        for i in 0..n {
            let mut q = p.clone();
            q.insert(i, (n - 1) as Var);
            out.push(q);
        }
    }
    out
}

#[test]
fn import_ordered_all_permutations_up_to_five_variables() {
    let mut rng = Rng(37);
    let mut m = Manager::new();
    let mut d = Manager::new();
    let mut scratch = OrderScratch::new();
    for n in 1..=5u32 {
        m.reset();
        for _ in 0..n {
            m.new_var();
        }
        let perms = permutations(n as usize);
        assert_eq!(perms.len(), (1..=n as usize).product::<usize>());
        let funcs: Vec<Bdd> = if n <= 3 {
            (0..1u64 << (1 << n))
                .map(|bits| from_table(&mut m, &table_of_index(n, bits)))
                .collect()
        } else {
            (0..12)
                .map(|_| {
                    let t: Table = (0..1usize << n).map(|_| rng.bool()).collect();
                    from_table(&mut m, &t)
                })
                .collect()
        };
        for perm in &perms {
            for &f in &funcs {
                import_ordered_checked(&m, &mut d, n, f, perm, &mut scratch);
                import_ordered_checked(&m, &mut d, n, !f, perm, &mut scratch);
            }
        }
    }
}

#[test]
fn import_ordered_random_permutations_up_to_twelve_variables() {
    let mut rng = Rng(41);
    let mut m = Manager::new();
    let mut d = Manager::new();
    let mut scratch = OrderScratch::new();
    for round in 0..60 {
        let n = 5 + (round % 8) as u32;
        m.reset();
        for _ in 0..n {
            m.new_var();
        }
        // A random permutation, every third round spread over twice the variables.
        let mut perm: Vec<Var> = (0..n).collect();
        for i in (1..n as usize).rev() {
            perm.swap(i, rng.below(i as u64 + 1) as usize);
        }
        if round % 3 == 0 {
            for x in &mut perm {
                *x = 2 * *x + 1;
            }
        }
        let density = 1 + rng.below(7);
        let t: Table = (0..1usize << n).map(|_| rng.below(8) < density).collect();
        let f = from_table(&mut m, &t);
        import_ordered_checked(&m, &mut d, n, f, &perm, &mut scratch);
        let (g, _) = random_expr(&mut m, &mut rng, n, 7);
        import_ordered_checked(&m, &mut d, n, g, &perm, &mut scratch);
        // Into a manager that already holds other functions: the same handle as there.
        let h = d
            .import_ordered(&m, g, &perm, usize::MAX, &mut scratch)
            .unwrap();
        let k = d
            .import_ordered(&m, f, &perm, usize::MAX, &mut scratch)
            .unwrap();
        assert_eq!(
            d.import_ordered(&m, g, &perm, usize::MAX, &mut scratch),
            Some(h)
        );
        assert_eq!(
            d.import_ordered(&m, !f, &perm, usize::MAX, &mut scratch),
            Some(!k)
        );
    }
}

#[test]
fn import_ordered_memo_distinguishes_variables() {
    // Two nodes with the same pair of children under different variables, both of which go
    // below the children's variables: their images share the pair and differ only in `x`.
    let mut m = new_manager(5);
    let x: Vec<Bdd> = (0..5).map(|v| m.lit(v, true)).collect();
    let a = m.and(x[0], x[1]);
    let b = m.xor(x[0], x[1]);
    let g1 = m.ite(x[2], a, b);
    let g2 = m.ite(x[3], a, b);
    let f = m.ite(x[4], g1, g2);
    let map = [4, 3, 0, 1, 2];
    let mut d = Manager::new();
    let mut scratch = OrderScratch::new();
    import_ordered_checked(&m, &mut d, 5, f, &map, &mut scratch);
}

#[test]
fn import_ordered_identity_is_import() {
    let mut rng = Rng(43);
    let mut m = Manager::new();
    let mut scratch = OrderScratch::new();
    for round in 0..40 {
        let n = 2 + (round % 11) as u32;
        m.reset();
        for _ in 0..n {
            m.new_var();
        }
        let (f, _) = random_expr(&mut m, &mut rng, n, 7);
        let id: Vec<Var> = (0..n).collect();
        let mut a = Manager::new();
        let mut b = Manager::new();
        let fa = a.import(&m, f);
        let fb = b
            .import_ordered(&m, f, &id, usize::MAX, &mut scratch)
            .unwrap();
        assert_eq!(fa, fb);
        assert_eq!(a.num_nodes(), b.num_nodes(), "exactly the nodes of f");
        assert_eq!(b.num_nodes(), m.node_count(f));
    }
    // Constants.
    let mut b = Manager::new();
    assert_eq!(
        b.import_ordered(&m, Bdd::TRUE, &[], 1, &mut scratch),
        Some(Bdd::TRUE)
    );
    assert_eq!(
        b.import_ordered(&m, Bdd::FALSE, &[], 1, &mut scratch),
        Some(Bdd::FALSE)
    );
}

#[test]
fn import_ordered_bounded() {
    // The hidden-weighted-bit-like function x0 x1 OR x2 x3 OR ... with the pairs interleaved
    // in the source and separated in the destination: linear one way, exponential the other.
    const PAIRS: u32 = 8;
    let mut m = new_manager(2 * PAIRS);
    let mut f = Bdd::FALSE;
    for i in 0..PAIRS {
        let a = m.lit(2 * i, true);
        let b = m.lit(2 * i + 1, true);
        let ab = m.and(a, b);
        f = m.or(f, ab);
    }
    let size = m.node_count(f);
    assert!(size <= 2 * PAIRS as usize + 1, "{size}");
    // x(2i) -> i, x(2i+1) -> PAIRS + i.
    let map: Vec<Var> = (0..2 * PAIRS)
        .map(|v| if v % 2 == 0 { v / 2 } else { PAIRS + v / 2 })
        .collect();
    let mut scratch = OrderScratch::new();
    let mut d = Manager::new();
    let g = d
        .import_ordered(&m, f, &map, usize::MAX, &mut scratch)
        .unwrap();
    let big = d.node_count(g);
    assert!(big > 1 << PAIRS, "{big}");
    // Bounded by `max_nodes`: gives up as soon as the manager holds more.
    for max in [size, 4 * size, big / 2] {
        d.reset();
        assert_eq!(d.import_ordered(&m, f, &map, max, &mut scratch), None);
        assert!(
            d.num_nodes() <= max + 2 * PAIRS as usize + 2,
            "{}",
            d.num_nodes()
        );
        assert!(!d.overflowed());
    }
    d.reset();
    let g2 = d.import_ordered(&m, f, &map, big + 2 * PAIRS as usize, &mut scratch);
    assert!(g2.is_some());
    // A manager already over `max_nodes` refuses at once.
    assert_eq!(d.import_ordered(&m, f, &map, 2, &mut scratch), None);
    // Bounded by the node limit: overflow, and a reset recovers.
    d.reset();
    d.set_node_limit(Some(100));
    assert_eq!(
        d.import_ordered(&m, f, &map, usize::MAX, &mut scratch),
        None
    );
    assert!(d.overflowed());
    assert!(d.num_nodes() <= 100);
    // An overflowed manager refuses at once.
    assert_eq!(
        d.import_ordered(&m, Bdd::TRUE, &map, usize::MAX, &mut scratch),
        None
    );
    d.reset();
    assert!(!d.overflowed());
    d.set_node_limit(Some(big + 64));
    let g3 = d
        .import_ordered(&m, f, &map, usize::MAX, &mut scratch)
        .unwrap();
    assert_eq!(d.node_count(g3), big);
    assert!(!d.overflowed());
    // The reverse map gives back the small function.
    let mut back = vec![0; 2 * PAIRS as usize];
    for (v, &x) in map.iter().enumerate() {
        back[x as usize] = v as Var;
    }
    let mut e = Manager::new();
    let f2 = e
        .import_ordered(&d, g3, &back, usize::MAX, &mut scratch)
        .unwrap();
    assert_eq!(e.node_count(f2), size);
    assert_eq!(to_table(&e, 2 * PAIRS, f2), to_table(&m, 2 * PAIRS, f));
}

/// `isop_small` on `f` against `isop`: the same cubes in the same order with the same literal
/// order, the cube and node counts, and no change to the manager. Returns the number of cubes.
fn check_small(m: &mut Manager, f: Bdd) -> usize {
    let (nodes, stats) = (m.num_nodes(), m.stats());
    let mut got: Vec<Vec<Lit>> = Vec::new();
    let r = m.isop_small(f, |c| got.push(c.to_vec()));
    assert_eq!(m.num_nodes(), nodes, "isop_small creates no node");
    assert_eq!(m.stats(), stats, "isop_small touches no table");
    let mut expected: Vec<Vec<Lit>> = Vec::new();
    m.isop(f, |c| expected.push(c.to_vec()));
    assert_eq!(got, expected);
    assert_eq!(r, Some((expected.len(), m.node_count(f))));
    expected.len()
}

/// `isop_small` on `f`, which depends on more than six variables: `None`, nothing emitted, the
/// manager unchanged.
fn check_not_small(m: &Manager, f: Bdd) {
    let (nodes, stats) = (m.num_nodes(), m.stats());
    let mut emitted = 0;
    assert_eq!(m.isop_small(f, |_| emitted += 1), None);
    assert_eq!(emitted, 0);
    assert_eq!(m.num_nodes(), nodes);
    assert_eq!(m.stats(), stats);
}

/// `from_table` with bit `i` of a point standing for the variable `vars[i]` (ascending).
fn from_table_on(m: &mut Manager, t: &[bool], vars: &[Var]) -> Bdd {
    if t.len() == 1 {
        return if t[0] { Bdd::TRUE } else { Bdd::FALSE };
    }
    let i = (t.len().trailing_zeros() - 1) as usize;
    let (lo, hi) = t.split_at(t.len() / 2);
    let lo = from_table_on(m, lo, vars);
    let hi = from_table_on(m, hi, vars);
    let x = m.lit(vars[i], true);
    m.ite(x, hi, lo)
}

#[test]
fn isop_small_all_functions_up_to_four_variables() {
    let mut m = Manager::new();
    let mut total = 0;
    for n in 0..=4u32 {
        for bits in 0..1u64 << (1 << n) {
            if bits % 512 == 0 {
                m.reset();
                for _ in 0..n {
                    m.new_var();
                }
            }
            let t = table_of_index(n, bits);
            let f = from_table(&mut m, &t);
            total += check_small(&mut m, f);
        }
    }
    assert!(total > 65_536, "{total}");
    // The constants.
    let mut cubes = Vec::new();
    assert_eq!(
        m.isop_small(Bdd::TRUE, |c| cubes.push(c.to_vec())),
        Some((1, 1))
    );
    assert_eq!(cubes, vec![Vec::<Lit>::new()]);
    assert_eq!(
        m.isop_small(Bdd::FALSE, |_| panic!("a cube of FALSE")),
        Some((0, 1))
    );
}

#[test]
fn isop_small_random_functions_of_five_and_six_variables() {
    let mut rng = Rng(47);
    let mut m = Manager::new();
    for n in [5u32, 6] {
        for k in 0..20_000 {
            if k % 256 == 0 {
                m.reset();
                for _ in 0..n {
                    m.new_var();
                }
            }
            // Dense, sparse and balanced tables.
            let bits = match k % 3 {
                0 => rng.next(),
                1 => rng.next() & rng.next() & rng.next(),
                _ => rng.next() | rng.next() | rng.next(),
            };
            let t = table_of_index(n, bits);
            let f = from_table(&mut m, &t);
            check_small(&mut m, f);
            check_small(&mut m, !f);
        }
    }
}

#[test]
fn isop_small_structured_functions() {
    let mut m = new_manager(6);
    let lits: Vec<Bdd> = (0..6).map(|v| m.lit(v, true)).collect();
    // Parity of 2 to 6 variables.
    let mut parity = Bdd::FALSE;
    for &x in &lits {
        parity = m.xor(parity, x);
        check_small(&mut m, parity);
        check_small(&mut m, !parity);
    }
    assert_eq!(m.node_count(parity), 7);
    // Thresholds "at least k of the six", by the table.
    for k in 0..=7u32 {
        let t: Table = (0..64usize).map(|p| p.count_ones() >= k).collect();
        let f = from_table(&mut m, &t);
        check_small(&mut m, f);
        check_small(&mut m, !f);
    }
    // Every cube over the six variables (each variable absent, positive or negative).
    for code in 0..729u32 {
        let mut cube = Bdd::TRUE;
        let mut c = code;
        for &x in &lits {
            let l = match c % 3 {
                0 => Bdd::TRUE,
                1 => x,
                _ => !x,
            };
            cube = m.and(cube, l);
            c /= 3;
        }
        assert_eq!(check_small(&mut m, cube), 1);
        check_small(&mut m, !cube);
    }
}

#[test]
fn isop_small_scattered_support() {
    // Six variables of 48 in a manager that holds other functions as well, so that the node
    // indices of a function are not contiguous and the variable-to-bit mapping matters.
    let mut rng = Rng(53);
    let mut m = new_manager(48);
    let supports: [&[Var]; 4] = [
        &[3, 17, 18, 29, 40, 41],
        &[0, 1, 2, 45, 46, 47],
        &[5, 12, 33, 34, 39],
        &[7, 44],
    ];
    for round in 0..3000 {
        let vars = supports[round % supports.len()];
        let t = table_of_index(vars.len() as u32, rng.next());
        let f = from_table_on(&mut m, &t, vars);
        // Unrelated nodes between the functions.
        let a = m.lit(rng.below(48) as Var, true);
        let b = m.lit(rng.below(48) as Var, false);
        let _ = m.xor(a, b);
        check_small(&mut m, f);
        check_small(&mut m, !f);
        assert!(m.support(f).iter().all(|v| vars.contains(v)));
    }
}

#[test]
fn isop_small_gives_up_above_six_variables() {
    let mut rng = Rng(59);
    let mut m = new_manager(48);
    // Parity of seven and of 40 variables.
    let mut parity = Bdd::FALSE;
    for v in 0..40 {
        let x = m.lit(v, true);
        parity = m.xor(parity, x);
        if v >= 6 {
            check_not_small(&m, parity);
            check_not_small(&m, !parity);
        } else {
            check_small(&mut m, parity);
        }
    }
    // Random functions of seven scattered variables, each depending on all seven.
    let vars: [Var; 7] = [2, 9, 10, 23, 30, 41, 47];
    let mut checked = 0;
    for _ in 0..2000 {
        let t: Table = (0..128).map(|_| rng.bool()).collect();
        let f = from_table_on(&mut m, &t, &vars);
        if m.support(f).len() == 7 {
            check_not_small(&m, f);
            check_not_small(&m, !f);
            checked += 1;
        }
    }
    assert!(checked > 1900, "{checked}");
    // A single cube of seven literals, and a function of hundreds of nodes.
    let mut cube = Bdd::TRUE;
    for &v in &vars {
        let x = m.lit(v, v % 2 == 0);
        cube = m.and(cube, x);
    }
    check_not_small(&m, cube);
    let mut big = new_manager(12);
    let t: Table = (0..1usize << 12).map(|_| rng.bool()).collect();
    let f = from_table(&mut big, &t);
    assert!(big.node_count(f) > 300, "{}", big.node_count(f));
    check_not_small(&big, f);
}

#[test]
fn node_count_capped_against_node_count() {
    let mut rng = Rng(61);
    let mut m = Manager::new();
    let mut scratch = OrderScratch::new();
    let mut weights = Vec::new();
    for round in 0..200 {
        let n = 1 + (round % 12) as u32;
        m.reset();
        for _ in 0..n {
            m.new_var();
        }
        let t: Table = (0..1usize << n).map(|_| rng.bool()).collect();
        let f = from_table(&mut m, &t);
        let size = m.node_count(f);
        for cap in [
            0,
            1,
            2,
            size / 2,
            size - 1,
            size,
            size + 1,
            2 * size,
            usize::MAX,
        ] {
            assert_eq!(m.node_count_capped(f, cap, &mut scratch), size.min(cap));
            assert_eq!(m.node_count_capped(!f, cap, &mut scratch), size.min(cap));
        }
        // The same buffers serve the weights in between.
        assert_eq!(m.var_weights(f, &mut scratch, &mut weights), size);
    }
    for f in [Bdd::TRUE, Bdd::FALSE] {
        assert_eq!(m.node_count_capped(f, 0, &mut scratch), 0);
        assert_eq!(m.node_count_capped(f, 1, &mut scratch), 1);
        assert_eq!(m.node_count_capped(f, 5, &mut scratch), 1);
    }
}

#[test]
fn import_with_reuses_its_buffers() {
    // Two managers fed the same sequence of imports, one with `import`, one with `import_with`
    // and one scratch for all calls, hold the same nodes and give the same handles, also when
    // the destination holds earlier functions.
    let mut rng = Rng(67);
    let mut m = Manager::new();
    let mut a = Manager::new();
    let mut b = Manager::new();
    let mut scratch = OrderScratch::new();
    for round in 0..300 {
        let n = 1 + (round % 12) as u32;
        m.reset();
        for _ in 0..n {
            m.new_var();
        }
        if round % 50 == 0 {
            a.reset();
            b.reset();
        }
        let (f, t) = random_expr(&mut m, &mut rng, n, 6);
        let fa = a.import(&m, f);
        let fb = b.import_with(&m, f, &mut scratch);
        assert_eq!(fa, fb);
        assert_eq!(a.num_nodes(), b.num_nodes());
        assert_eq!(a.num_vars(), b.num_vars());
        assert_eq!(to_table(&b, n, fb), t);
        assert_eq!(b.import_with(&m, !f, &mut scratch), !fb);
    }
    assert_eq!(b.import_with(&m, Bdd::TRUE, &mut scratch), Bdd::TRUE);
    assert_eq!(b.import_with(&m, Bdd::FALSE, &mut scratch), Bdd::FALSE);
}
