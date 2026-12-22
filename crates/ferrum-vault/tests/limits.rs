//! The rate limit (no burst) and the concurrency caps, timed with a fake
//! clock.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ferrum_vault::engine::limits::{Clock, FakeClock, Limits, RateLimited, RateSpec};

const SPEC: RateSpec = RateSpec { per_second: 5, concurrent: 4 };

#[test]
fn requests_are_evenly_spaced_from_the_first() {
    let clock = FakeClock::new();
    let l = Limits::new(8);
    for _ in 0..30 {
        drop(l.acquire("loremapi", SPEC, None, &clock).unwrap());
    }
    // no initial burst: the first goes at once, then one each 200 ms
    let slept = clock.slept();
    assert_eq!(slept.len(), 29);
    assert!(slept.iter().all(|d| *d == Duration::from_millis(200)), "{slept:?}");
}

#[test]
fn a_sliding_second_holds_at_most_per_second_requests() {
    // Requests of a hungry caller from idle, and again after a long idle period: the times
    // at which they are admitted never put more than 5 into any [t, t + 1 s).
    let clock = FakeClock::new();
    let l = Limits::new(8);
    let mut at: Vec<Duration> = Vec::new();
    for round in 0..2 {
        if round == 1 {
            clock.advance(Duration::from_millis(3_300));
        }
        for _ in 0..12 {
            drop(l.acquire("t", SPEC, None, &clock).unwrap());
            at.push(clock.now());
        }
    }
    for (i, t0) in at.iter().enumerate() {
        let n = at[i..].iter().take_while(|t| **t < *t0 + Duration::from_secs(1)).count();
        assert!(n <= 5, "{n} requests in [{t0:?}, +1 s): {at:?}");
    }
}

#[test]
fn an_idle_period_saves_no_burst() {
    let clock = FakeClock::new();
    let l = Limits::new(8);
    clock.advance(Duration::from_secs(60));
    for _ in 0..2 {
        drop(l.acquire("t", SPEC, None, &clock).unwrap());
    }
    assert_eq!(clock.slept(), vec![Duration::from_millis(200)], "the first goes at once, the second waits");
}

#[test]
fn a_single_fetch_gives_up_after_ten_seconds_of_waiting() {
    // Time does not move: every taken token pushes the next one further out.
    let clock = FakeClock::frozen();
    let l = Limits::new(8);
    let spec = RateSpec { per_second: 1, concurrent: 4 };
    let max = Some(Duration::from_secs(10));
    drop(l.acquire("s", spec, max, &clock).unwrap());
    assert!(clock.slept().is_empty());
    for i in 1..=10u64 {
        drop(l.acquire("s", spec, max, &clock).unwrap());
        assert_eq!(*clock.slept().last().unwrap(), Duration::from_secs(i));
    }
    let err = l.acquire("s", spec, max, &clock).err().unwrap();
    assert_eq!(err, RateLimited { wait: Duration::from_secs(11) });
    // The refused request took no token: the next one is refused the same way.
    assert_eq!(l.acquire("s", spec, max, &clock).err().unwrap(), RateLimited { wait: Duration::from_secs(11) });
    // Without a limit (plans, tests) it waits.
    drop(l.acquire("s", spec, None, &clock).unwrap());
    assert_eq!(*clock.slept().last().unwrap(), Duration::from_secs(11));
    // Another key is not affected.
    drop(l.acquire("other", spec, max, &clock).unwrap());
    assert_eq!(clock.slept().len(), 11);
}

fn run_parallel(l: Arc<Limits>, keys: Vec<(&'static str, RateSpec)>, threads: usize) -> (usize, usize) {
    let clock = Arc::new(FakeClock::new());
    let per_key = Arc::new(AtomicUsize::new(0));
    let total = Arc::new(AtomicUsize::new(0));
    let mut hs = Vec::new();
    for i in 0..threads {
        let (l, clock, per_key, total) = (l.clone(), clock.clone(), per_key.clone(), total.clone());
        let (key, spec) = keys[i % keys.len()];
        hs.push(std::thread::spawn(move || {
            for _ in 0..5 {
                let p = l.acquire(key, spec, None, &*clock).unwrap();
                per_key.fetch_max(l.in_flight(key), Ordering::SeqCst);
                total.fetch_max(l.total_in_flight(), Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(2));
                drop(p);
            }
        }));
    }
    for h in hs {
        h.join().unwrap();
    }
    assert_eq!(l.total_in_flight(), 0);
    (per_key.load(Ordering::SeqCst), total.load(Ordering::SeqCst))
}

#[test]
fn at_once_per_key() {
    let l = Arc::new(Limits::new(8));
    let (per_key, _) = run_parallel(l, vec![("a", RateSpec { per_second: 1000, concurrent: 2 })], 8);
    assert!((1..=2).contains(&per_key), "{per_key}");
}

#[test]
fn at_once_over_all_keys() {
    let l = Arc::new(Limits::new(3));
    let spec = RateSpec { per_second: 1000, concurrent: 8 };
    let (_, total) = run_parallel(l, vec![("a", spec), ("b", spec), ("c", spec)], 12);
    assert!((1..=3).contains(&total), "{total}");
}

#[test]
fn concurrency_is_clamped_to_eight() {
    let l = Arc::new(Limits::new(64));
    let (per_key, _) = run_parallel(l, vec![("a", RateSpec { per_second: 1000, concurrent: 50 })], 16);
    assert!(per_key <= 8, "{per_key}");
}

#[test]
fn terminals_have_a_total_of_their_own_and_leave_a_slot_of_each_key() {
    use ferrum_vault::engine::limits::Class;
    let l = Limits::new(2);
    let c = FakeClock::new();
    let spec = RateSpec { per_second: 100, concurrent: 2 };
    let take = |class, key: &str| l.acquire_as(class, key, spec, None, &c).unwrap();
    // two of each side at once, though the total of either is two
    let held = [take(Class::Terminal, "a"), take(Class::Terminal, "b"), take(Class::Main, "a"), take(Class::Main, "b")];
    assert_eq!(l.total_in_flight(), 4);
    // the key's own bound holds over both sides
    assert_eq!((l.in_flight("a"), l.in_flight("b")), (2, 2));
    drop(held);
    assert_eq!(l.total_in_flight(), 0);
    // a key with one slot is still a terminal's when it is free
    drop(l.acquire_as(Class::Terminal, "c", RateSpec { per_second: 100, concurrent: 1 }, None, &c).unwrap());
}
