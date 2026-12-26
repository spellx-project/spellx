// SPDX-License-Identifier: GPL-2.0-only

//! A fixed number of tasks on every CPU that work through a queue.
//!
//! The kernel can run only so many tasks, so a program must not start one for each thing that
//! it wants.

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::future::{poll_fn, Future};
use core::task::{Poll, Waker};

use framework::cpu::{self, MAX_CPUS};
use framework::spin::SpinLock;
use framework::task::{spawn, Priority, SpawnError};

struct Queue<T> {
    waiting: VecDeque<T>,
    /// The tasks that have nothing to do.
    idle: Vec<Waker>,
}

pub struct Workers<T> {
    queues: [SpinLock<Queue<T>>; MAX_CPUS],
    tasks: usize,
}

impl<T: Send + Sync + 'static> Workers<T> {
    /// `tasks` is their number on each CPU.
    pub const fn new(tasks: usize) -> Self {
        Self {
            queues: [const {
                SpinLock::new(Queue {
                    waiting: VecDeque::new(),
                    idle: Vec::new(),
                })
            }; MAX_CPUS],
            tasks,
        }
    }

    pub fn start<F>(&'static self, priority: Priority, run: fn(T) -> F) -> Result<(), SpawnError>
    where
        F: Future<Output = ()> + Send + 'static,
    {
        for (cpu, queue) in self.queues.iter().enumerate().take(cpu::count()) {
            // A few things at a time never take memory.
            let mut queue = queue.lock();
            queue.waiting.reserve(self.tasks);
            queue.idle.reserve(self.tasks);
            drop(queue);
            for _ in 0..self.tasks {
                spawn(cpu, priority, async move {
                    while let Some(work) = self.next(cpu).await {
                        run(work).await;
                    }
                })?;
            }
        }
        Ok(())
    }

    /// Leaves it to the tasks of this CPU, oldest first.
    pub fn add(&self, work: T) {
        let Some(queue) = self.queues.get(cpu::current_id()) else {
            return;
        };
        let idle = {
            let mut queue = queue.lock();
            queue.waiting.push_back(work);
            queue.idle.pop()
        };
        if let Some(task) = idle {
            task.wake();
        }
    }

    /// Whether every task waits for something to do.
    #[cfg(feature = "selftest")]
    pub fn all_idle(&self) -> bool {
        let queues = self.queues.iter().take(cpu::count());
        queues
            .map(|queue| queue.lock())
            .all(|queue| queue.waiting.is_empty() && queue.idle.len() == self.tasks)
    }

    fn next(&self, cpu: usize) -> impl Future<Output = Option<T>> + Send + use<'_, T> {
        poll_fn(move |context| {
            let Some(queue) = self.queues.get(cpu) else {
                return Poll::Ready(None);
            };
            let mut queue = queue.lock();
            if let Some(work) = queue.waiting.pop_front() {
                return Poll::Ready(Some(work));
            }
            let own = context.waker();
            if !queue.idle.iter().any(|task| task.will_wake(own)) {
                queue.idle.push(own.clone());
            }
            Poll::Pending
        })
    }
}
