//! The kernel against a truth-table reference.
//!
//! The kernel puts newer (larger) variables on top. Points are numbered to match: point `p`
//! gives variable `i` the value `(p >> i) & 1`, so the top variable of a table over `n` variables,
//! `n - 1`, is the most significant bit and its cofactors are the two halves of the table.

use cursor_bdd::{Bdd, CoverGc, CoverStop, Lit, Manager, Var};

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

/// Imports `f` of `src` into the empty `dst` and checks the copy; returns its handle.
fn import_checked(src: &Manager, dst: &mut Manager, n: u32, f: Bdd) -> Bdd {
    dst.reset();
    let g = dst.import(src, f);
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
