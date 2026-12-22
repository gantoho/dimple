//! Small fixed-size background executors.
//!
//! The UI owns every state transition; workers only perform bounded blocking
//! work and report through a channel plus a posted wake-up. Threads live for
//! the process lifetime, but their count is fixed at startup: one capture
//! worker, two CPU workers (encoding/decoding/file IO), and one network worker
//! for the opt-in update flow. Replacing per-task `thread::spawn` keeps
//! cancellation churn from creating an unbounded number of OS threads.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;

struct Task {
    token: JobToken,
    run: Box<dyn FnOnce(JobToken) + Send + 'static>,
}

/// Cancels a task that has not started yet. A task already executing is allowed
/// to reach its next safe boundary; its result channel is dropped by the caller.
pub(crate) struct JobHandle(JobToken);

/// Clone of a task's cancellation flag, passed into CPU work so an executing
/// encode can stop between DIB, PNG and file-write stages.
#[derive(Clone)]
pub(crate) struct JobToken(Arc<AtomicBool>);

impl JobToken {
    pub(crate) fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

impl JobHandle {
    pub(crate) fn cancel(&self) {
        self.0.0.store(true, Ordering::Release);
    }
}

struct WorkerPool {
    queue: Arc<(Mutex<VecDeque<Task>>, Condvar)>,
}

impl WorkerPool {
    fn start(name: &str, threads: usize) -> Self {
        let queue = Arc::new((Mutex::new(VecDeque::<Task>::new()), Condvar::new()));
        for index in 0..threads {
            let queue = Arc::clone(&queue);
            let _ = thread::Builder::new()
                .name(format!("dimple-{name}-{index}"))
                .spawn(move || {
                    loop {
                        let task = {
                            let mut guard = match queue.0.lock() {
                                Ok(guard) => guard,
                                Err(_) => return,
                            };
                            loop {
                                if let Some(task) = guard.pop_front() {
                                    break task;
                                }
                                guard = match queue.1.wait(guard) {
                                    Ok(guard) => guard,
                                    Err(_) => return,
                                };
                            }
                        };
                        if !task.token.is_cancelled() {
                            (task.run)(task.token);
                        }
                    }
                });
        }
        Self { queue }
    }

    fn spawn(&self, task: impl FnOnce(JobToken) + Send + 'static) -> JobHandle {
        let token = JobToken(Arc::new(AtomicBool::new(false)));
        let handle = JobHandle(token.clone());
        match self.queue.0.lock() {
            Ok(mut queue) => {
                queue.push_back(Task {
                    token,
                    run: Box::new(task),
                });
                self.queue.1.notify_one();
            }
            Err(_) => {
                // A panicked worker poisoned the queue; drop the task rather
                // than blocking the UI thread.
            }
        }
        handle
    }
}

static CAPTURE: OnceLock<WorkerPool> = OnceLock::new();
static CPU: OnceLock<WorkerPool> = OnceLock::new();
static NETWORK: OnceLock<WorkerPool> = OnceLock::new();
static UIA: OnceLock<WorkerPool> = OnceLock::new();

pub(crate) fn spawn_capture(task: impl FnOnce() + Send + 'static) -> JobHandle {
    CAPTURE
        .get_or_init(|| WorkerPool::start("capture", 1))
        .spawn(move |_| task())
}

pub(crate) fn spawn_cpu(task: impl FnOnce(JobToken) + Send + 'static) -> JobHandle {
    CPU.get_or_init(|| WorkerPool::start("cpu", 2)).spawn(task)
}

pub(crate) fn spawn_network(task: impl FnOnce() + Send + 'static) -> JobHandle {
    NETWORK
        .get_or_init(|| WorkerPool::start("network", 1))
        .spawn(move |_| task())
}

/// UI Automation queries run on one dedicated thread (ADR-0030) because a
/// cross-process provider can block; the UI thread and capture pool stay free.
pub(crate) fn spawn_uia(task: impl FnOnce(JobToken) + Send + 'static) -> JobHandle {
    UIA.get_or_init(|| WorkerPool::start("uia", 1)).spawn(task)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use super::*;

    #[test]
    fn cancelling_a_queued_task_prevents_it_from_running() {
        let pool = WorkerPool::start("test", 1);
        let (release_tx, release_rx) = std::sync::mpsc::sync_channel::<()>(0);
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let _blocker = pool.spawn(move |_| {
            let _ = release_rx.recv();
            let _ = done_tx.send(());
        });
        let ran = Arc::new(AtomicBool::new(false));
        let ran_in_task = Arc::clone(&ran);
        let cancelled = pool.spawn(move |_| {
            ran_in_task.store(true, Ordering::Release);
        });
        cancelled.cancel();
        release_tx.send(()).expect("release worker");
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("blocker completes");
        std::thread::sleep(Duration::from_millis(50));
        assert!(!ran.load(Ordering::Acquire));
    }
}
