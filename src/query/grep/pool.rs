//! Threads that stay for a whole scan.

use anyhow::{Result, anyhow};
use std::{
    collections::BTreeMap,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        mpsc::{self, Receiver, Sender},
    },
    thread::Scope,
};

/// Runs jobs on threads that end when it is dropped, the one with the lowest
/// key first. A job that panics is answered with an error, since whoever waits
/// for it would otherwise wait for ever. Rule: docs/formats.md `grep_threads`.
pub(super) struct Pool<K, J, R> {
    jobs: Arc<Mutex<BTreeMap<K, J>>>,
    /// Tells of each job.
    more: Sender<()>,
    done: Receiver<Result<R>>,
    /// How many jobs were sent and not answered.
    pub running: usize,
}

impl<K: Ord + Send, J: Send, R: Send> Pool<K, J, R> {
    pub fn start<'scope>(
        scope: &'scope Scope<'scope, '_>,
        threads: usize,
        work: impl Fn(J, &mut Vec<u8>) -> R + Copy + Send + 'scope,
    ) -> Self
    where
        K: 'scope,
        J: 'scope,
        R: 'scope,
    {
        let jobs = Arc::new(Mutex::new(BTreeMap::new()));
        let (more, queue) = mpsc::channel();
        let queue = Arc::new(Mutex::new(queue));
        let (answer, done) = mpsc::channel();
        for _ in 0..threads {
            let (jobs, queue, answer) = (Arc::clone(&jobs), Arc::clone(&queue), answer.clone());
            scope.spawn(move || {
                let mut buf = Vec::new();
                loop {
                    let more = held(&queue).recv();
                    if more.is_err() {
                        return;
                    }
                    let first = held(&jobs).pop_first();
                    let Some((_, job)) = first else { continue };
                    let result = catch_unwind(AssertUnwindSafe(|| work(job, &mut buf)));
                    let result = result.map_err(|_| anyhow!("a thread of grep panicked"));
                    if answer.send(result).is_err() {
                        return;
                    }
                }
            });
        }
        Self {
            jobs,
            more,
            done,
            running: 0,
        }
    }

    pub fn send(&mut self, key: K, job: J) -> Result<()> {
        held(&self.jobs).insert(key, job);
        self.more
            .send(())
            .map_err(|_| anyhow!("the threads of grep ended"))?;
        self.running += 1;
        Ok(())
    }

    /// The result of a job that has ended and was not answered for yet.
    pub fn ended(&mut self) -> Result<Option<R>> {
        let result = self.done.try_recv().ok();
        self.running -= usize::from(result.is_some());
        result.transpose()
    }

    /// Waits for the next job to end, whichever it is.
    pub fn wait(&mut self) -> Result<R> {
        let result = self.done.recv()?;
        self.running -= 1;
        result
    }
}

fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
