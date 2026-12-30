// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto. Written for datvtools, not part of OnAir.

//! A few threads that wait for work. The decoder has jobs of a fraction of a millisecond;
//! starting a thread for each would cost as much as the jobs (0.1 ms on Windows).

use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread::{self, JoinHandle};

/// Threads that share a list of jobs, the caller's included.
const THREADS: usize = 4;

/// Runs `f` on jobs `J`; every thread keeps a `W` as its memory.
pub struct Pool<W, J, R> {
    f: fn(&mut W, J) -> R,
    own: W,
    /// Started with the first list of more than one job.
    others: Option<Others<J, R>>,
}

struct Others<J, R> {
    jobs: Vec<Sender<(usize, J)>>,
    results: Receiver<(usize, thread::Result<R>)>,
    threads: Vec<JoinHandle<()>>,
}

impl<W, J, R> Pool<W, J, R>
where
    W: Default + 'static,
    J: Send + 'static,
    R: Send + 'static,
{
    pub fn new(f: fn(&mut W, J) -> R) -> Self {
        Self {
            f,
            own: W::default(),
            others: None,
        }
    }

    /// Does all jobs; the results come in the order of the jobs.
    pub fn run(&mut self, jobs: Vec<J>) -> Vec<R> {
        if jobs.len() < 2 {
            let (f, own) = (self.f, &mut self.own);
            return jobs.into_iter().map(|j| f(own, j)).collect();
        }
        let f = self.f;
        let others = self.others.get_or_insert_with(|| Others::start(f));
        let mut out: Vec<Option<R>> = jobs.iter().map(|_| None).collect();
        let share = others.jobs.len() + 1;
        let (mut mine, mut sent) = (Vec::new(), 0);
        for (i, job) in jobs.into_iter().enumerate() {
            match others.jobs.get(i % share) {
                // a send cannot fail: the threads end only when the sender is gone
                Some(to) => match to.send((i, job)) {
                    Ok(()) => sent += 1,
                    Err(e) => mine.push(e.0),
                },
                None => mine.push((i, job)),
            }
        }
        for (i, job) in mine {
            out[i] = Some(f(&mut self.own, job));
        }
        for _ in 0..sent {
            match others.results.recv() {
                Ok((i, Ok(r))) => out[i] = Some(r),
                Ok((_, Err(panic))) => resume_unwind(panic),
                Err(_) => break,
            }
        }
        out.into_iter().flatten().collect()
    }
}

impl<J: Send + 'static, R: Send + 'static> Others<J, R> {
    fn start<W: Default + 'static>(f: fn(&mut W, J) -> R) -> Self {
        let n = thread::available_parallelism().map_or(1, |n| n.get().min(THREADS));
        let (done, results) = channel();
        let (mut jobs, mut threads) = (Vec::new(), Vec::new());
        for _ in 1..n {
            let (tx, rx) = channel::<(usize, J)>();
            let done = done.clone();
            jobs.push(tx);
            threads.push(thread::spawn(move || {
                let mut w = W::default();
                for (i, job) in rx {
                    let r = catch_unwind(AssertUnwindSafe(|| f(&mut w, job)));
                    if done.send((i, r)).is_err() {
                        break;
                    }
                }
            }));
        }
        Self {
            jobs,
            results,
            threads,
        }
    }
}

impl<J, R> Drop for Others<J, R> {
    fn drop(&mut self) {
        self.jobs.clear(); // the threads end when their sender is gone
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_keep_the_order_of_the_jobs() {
        let mut p: Pool<u32, u64, u64> = Pool::new(|calls, j| {
            *calls += 1;
            j * j
        });
        for n in [0u64, 1, 2, 3, 50] {
            let want: Vec<u64> = (0..n).map(|j| j * j).collect();
            assert_eq!(p.run((0..n).collect()), want);
        }
    }

    #[test]
    fn a_panic_in_a_job_reaches_the_caller() {
        let mut p: Pool<(), u32, u32> = Pool::new(|(), j| {
            assert_ne!(j, 0, "job 0 fails");
            j
        });
        let r = catch_unwind(AssertUnwindSafe(|| p.run(vec![0, 1, 2])));
        assert!(r.is_err());
    }
}
