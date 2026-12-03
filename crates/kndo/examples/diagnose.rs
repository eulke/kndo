//! Diagnostic tool: breaks down ambiguous references by receiver kind & top names
//! on any real repository so `.scm` and resolver improvements are 100% data-driven.

use kndo::{Kndo, Receiver, Resolution};
use std::collections::BTreeMap;

fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("usage: diagnose <repo-path>");
    let ws = Kndo::open(&path).expect("open workspace");
    let g = ws.graph();

    let mut by_recv_kind: BTreeMap<&'static str, u64> = BTreeMap::new();
    let mut by_reason: BTreeMap<String, u64> = BTreeMap::new();
    let mut top_examples: BTreeMap<(String, &'static str), (u64, String)> = BTreeMap::new();

    for f in &g.files {
        for (i, res) in f.ref_resolutions.iter().enumerate() {
            if let Resolution::Ambiguous { reason, .. } = res {
                let r = &f.ir.references[i];
                let rk = match &r.receiver {
                    Receiver::None => "None(bare)",
                    Receiver::SelfType(_) => "SelfType",
                    Receiver::SuperType(_) => "SuperType",
                    Receiver::Type(_) => "Type(expr)",
                    Receiver::ValueOf(_) => "ValueOf(chain)",
                    Receiver::ElementOf(_) => "ElementOf(iter)",
                    Receiver::Namespace(_) => "Namespace",
                    Receiver::Unbound(_) => "Unbound(qual)",
                    Receiver::UntypedLocal(_) => "UntypedLocal",
                    Receiver::Implicit => "Implicit",
                    Receiver::Unknown => "Unknown(recv)",
                };
                *by_recv_kind.entry(rk).or_insert(0) += 1;
                *by_reason.entry(format!("{reason:?}")).or_insert(0) += 1;

                let sample_loc =
                    format!("{}:{} ({:?})", f.path, f.line_of(r.span.start), r.receiver);
                let entry = top_examples
                    .entry((r.name.to_string(), rk))
                    .or_insert((0, sample_loc));
                entry.0 += 1;
            }
        }
    }

    println!(
        "=== STATS: {:?} ({:.1}% decided) ===",
        g.stats,
        g.stats.decided_ratio() * 100.0
    );
    println!("By receiver kind: {by_recv_kind:?}");
    println!("By reason: {by_reason:?}");
    let mut sorted: Vec<_> = top_examples.into_iter().collect();
    sorted.sort_by_key(|a| std::cmp::Reverse(a.1.0));
    println!("Top 25 ambiguous (name, receiver_kind) -> count [sample]:");
    for ((name, rk), (cnt, loc)) in sorted.into_iter().take(25) {
        println!("  {cnt:>5}  {name:<24} {rk:<16} {loc}");
    }
}
