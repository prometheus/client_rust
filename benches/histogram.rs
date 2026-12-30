use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};
use prometheus_client::metrics::histogram::{
    exponential_buckets, Histogram, NativeHistogramConfig,
};
use std::hint::black_box;
use std::sync::{Barrier, OnceLock};
use std::time::{Duration, Instant};

const OBSERVATION: f64 = 64.0;

pub fn histogram(c: &mut Criterion) {
    let mut group = c.benchmark_group("observe");

    group.bench_function("histogram", |b| {
        let histogram = Histogram::new(exponential_buckets(1.0, 2.0, 10));

        b.iter(|| {
            histogram.observe(black_box(OBSERVATION));
        })
    });

    group.bench_function("native histogram", |b| {
        let histogram = Histogram::new_native(NativeHistogramConfig::with_schema(0));

        b.iter(|| {
            histogram.observe(black_box(OBSERVATION));
        })
    });

    group.bench_function("classic and native histogram", |b| {
        let histogram = Histogram::new_classic_and_native(
            exponential_buckets(1.0, 2.0, 10),
            NativeHistogramConfig::with_schema(0),
        );

        b.iter(|| {
            histogram.observe(black_box(OBSERVATION));
        })
    });

    group.finish();
}

fn observe_concurrently(h: &Histogram, writers: usize, iterations: u64, rounds: usize) -> Duration {
    let ready = Barrier::new(writers);
    let start = OnceLock::new();
    std::thread::scope(|scope| {
        let mut workers = Vec::with_capacity(writers);
        for id in 0..writers {
            let (ready, start) = (&ready, &start);
            workers.push(scope.spawn(move || {
                let mut state = 2 * id as u64 + 1;
                ready.wait();
                let start = start.get_or_init(Instant::now);
                for i in 0..iterations {
                    // Space out observations with CPU work instead of sleeping.
                    for _ in 0..rounds {
                        state = state.rotate_left(13).wrapping_mul(0x9e3779b97f4a7c15);
                    }
                    let bucket = state.wrapping_add(i) % 9;
                    h.observe(black_box(0.00075 * (1u32 << bucket) as f64));
                }
                start.elapsed()
            }));
        }
        // Exclude thread creation and teardown from the shared time interval.
        workers
            .into_iter()
            .map(|w| w.join().unwrap())
            .max()
            .unwrap()
    })
}

fn contention(c: &mut Criterion) {
    let mut group = c.benchmark_group("histogram contention");
    for writers in [1, 2, 4, 8, 12] {
        // One Criterion iteration includes one observation per writer.
        group.throughput(Throughput::Elements(writers as u64));
        for (name, rounds) in [("continuous", 0), ("with work", 256)] {
            group.bench_function(BenchmarkId::new(name, writers), |b| {
                let h = Histogram::new(exponential_buckets(0.001, 2.0, 8));
                b.iter_custom(|iterations| observe_concurrently(&h, writers, iterations, rounds));
            });
        }
    }
    group.finish();
}

criterion_group!(benches, histogram, contention);
criterion_main!(benches);
