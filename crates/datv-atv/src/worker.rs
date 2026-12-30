// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! A step of the chain on a thread of its own. Results are collected in the order the work was
//! handed in, at places that do not depend on timing, so that threads never change the output.

use std::io::Result;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread::JoinHandle;

pub(crate) struct Worker<I, O> {
    work: Option<Sender<I>>,
    results: Receiver<O>,
    open: usize,
    thread: Option<JoinHandle<()>>,
}

impl<I: Send + 'static, O: Send + 'static> Worker<I, O> {
    pub(crate) fn new(name: &str, mut f: impl FnMut(I) -> O + Send + 'static) -> Result<Self> {
        let (work, inbox) = channel::<I>();
        let (outbox, results) = channel();
        let thread = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                for i in inbox {
                    if outbox.send(f(i)).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            work: Some(work),
            results,
            open: 0,
            thread: Some(thread),
        })
    }

    pub(crate) fn give(&mut self, work: I) {
        if self.work.as_ref().is_some_and(|w| w.send(work).is_ok()) {
            self.open += 1;
        }
    }

    /// Results not yet taken.
    pub(crate) fn open(&self) -> usize {
        self.open
    }

    /// Waits for the oldest result still open; `None` when there is none.
    pub(crate) fn take(&mut self) -> Option<O> {
        self.open = self.open.checked_sub(1)?;
        self.results.recv().ok()
    }
}

impl<I, O> Drop for Worker<I, O> {
    fn drop(&mut self) {
        drop(self.work.take());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
