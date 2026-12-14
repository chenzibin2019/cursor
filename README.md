# CURSOR

A Rust implementation of CURSOR ("Configuration Update Synthesis Through Order Rules", Chen and Gao):
given an initial network configuration, a set of updates and safety properties, find an order of the
updates in which every intermediate configuration is safe.

The computation is one symbolic execution over Boolean "update applied" variables with BDD guards.
No configuration state is ever enumerated or simulated.

Work in progress. See `docs/plan.md` for the plan and `docs/design.md` for the implementation notes.
