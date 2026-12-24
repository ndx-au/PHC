//! Compile with rustc -O --edition 2024. Run under the same affinity as PHC.
//! Optional arguments are thread counts. Each thread runs the same amount of work.
#![forbid(unsafe_code)]
use std::{hint::black_box, sync::Barrier, thread, time::Instant};

fn main() {
    let mut widths: Vec<usize> = std::env::args()
        .skip(1)
        .map(|s| s.parse().expect("thread count"))
        .collect();
    if widths.is_empty() {
        widths = vec![1, 2, 4, 8, 16];
    }
    const STEPS: u64 = 100_000_000;
    println!("threads,seconds,iterations_per_second,checksum");
    for n in widths {
        assert!(n > 0);
        let ready = Barrier::new(n + 1);
        let start = Barrier::new(n + 1);
        thread::scope(|scope| {
            let workers: Vec<_> = (0..n)
                .map(|i| {
                    let (ready, start) = (&ready, &start);
                    scope.spawn(move || {
                        let mut x = black_box(i as u64 + 1);
                        ready.wait();
                        start.wait();
                        for _ in 0..STEPS {
                            x = x.rotate_left(13).wrapping_mul(0x9e3779b97f4a7c15) ^ (x >> 7);
                        }
                        black_box(x)
                    })
                })
                .collect();
            ready.wait();
            let now = Instant::now();
            start.wait();
            let checksum = workers
                .into_iter()
                .fold(0, |acc, t| acc ^ t.join().unwrap());
            let seconds = now.elapsed().as_secs_f64();
            println!(
                "{n},{seconds:.6},{:.0},{checksum:016x}",
                n as f64 * STEPS as f64 / seconds
            );
        });
    }
}
