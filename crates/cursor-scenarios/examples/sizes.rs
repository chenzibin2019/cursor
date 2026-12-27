//! Instance sizes and generation / lowering times for every scenario on `ba:100:3` and
//! `ba:450:3`. Run with `cargo run -p cursor-scenarios --release --example sizes`.

use std::time::Instant;

use cursor_model::Network;
use cursor_scenarios::{generate, topology, Params, Scenario};

fn main() {
    println!(
        "{:<10} {:<12} {:>7} {:>6} {:>8} {:>8} {:>6} {:>10} {:>10}",
        "topology",
        "scenario",
        "routers",
        "links",
        "sessions",
        "updates",
        "props",
        "gen ms",
        "lower ms"
    );
    for spec in ["ba:100:3", "ba:450:3"] {
        let topo = topology(spec, 1).expect("topology");
        for sc in Scenario::ALL {
            let params = Params::default();
            let t0 = Instant::now();
            let s = generate(sc, &topo, &params).expect("generate");
            let gen = t0.elapsed();
            let t1 = Instant::now();
            let net = Network::from_spec(&s).expect("lower");
            let lower = t1.elapsed();
            assert_eq!(net.num_updates(), s.updates.len());
            println!(
                "{:<10} {:<12} {:>7} {:>6} {:>8} {:>8} {:>6} {:>10.1} {:>10.1}",
                spec,
                sc.name(),
                s.routers.len(),
                s.links.len(),
                s.ibgp.len(),
                s.updates.len(),
                s.properties.len(),
                gen.as_secs_f64() * 1e3,
                lower.as_secs_f64() * 1e3,
            );
        }
    }
}
