//! Compare folder type-ahead and wildcard matching on identical generated names.
//! Run with: cargo run --release -p rf-core --example folder_matching_bench
//! Use the same example on the base commit and the changed commit on the same machine.
use rf_core::entry::{matches_patterns, typeahead_row};
use std::{hint::black_box, time::Instant};

fn measure(mut run: impl FnMut() -> usize) -> (f64, usize) {
    let expected = black_box(run());
    let mut times = [0.0; 9];
    for elapsed in &mut times {
        let start = Instant::now();
        assert_eq!(black_box(run()), expected);
        *elapsed = start.elapsed().as_secs_f64() * 1000.0;
    }
    times.sort_by(f64::total_cmp);
    (times[4], expected)
}

fn main() {
    let names: Vec<_> = (0..100_000).map(|i| format!("Document_{i:06}.{}", ["txt", "PDF", "png", "md", "lnk"][i % 5])).collect();
    for (label, query) in [("missing", "Z"), ("late", "Document_099999"), ("first", "Document_000000")] {
        let (ms, sum) = measure(|| (0..10).map(|_| typeahead_row(black_box(&names), black_box(query), 0).unwrap_or(names.len())).sum());
        println!("typeahead {label}: {ms:.4} ms for 10 scans (result sum {sum})");
    }
    for (label, pattern) in [("selective", "*.TXT;*.pdf"), ("all", "*.*"), ("complex", "Doc*9???.p?g")] {
        let (ms, count) = measure(|| names.iter().filter(|n| matches_patterns(black_box(pattern), black_box(n))).count());
        println!("pattern {label}: {ms:.4} ms (matched {count})");
    }
    let (ms, count) = measure(|| names.iter().enumerate().filter(|(i, n)| matches_patterns(black_box(["*.txt", "*.pdf", "*.png"][i % 3]), black_box(n))).count());
    println!("pattern alternating: {ms:.4} ms (matched {count})");
}
