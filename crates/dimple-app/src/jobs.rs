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
    queue: Arc<(Mutex<WorkerQueue>, Condvar)>,
}

struct WorkerQueue {
    tasks: VecDeque<Task>,
    shutdown: bool,
}

impl WorkerPool {
    fn start(name: &str, threads: usize) -> Result<Self, String> {
        if threads == 0 {
            return Err(format!("无法启动 {name} 工作池：线程数必须大于零"));
        }
        let queue = Arc::new((
            Mutex::new(WorkerQueue {
                tasks: VecDeque::new(),
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let mut handles = Vec::with_capacity(threads);
        for index in 0..threads {
            let worker_queue = Arc::clone(&queue);
            let handle = thread::Builder::new()
                .name(format!("dimple-{name}-{index}"))
                .spawn(move || {
                    loop {
                        let task = {
                            let mut guard = match worker_queue.0.lock() {
                                Ok(guard) => guard,
                                Err(_) => return,
                            };
                            loop {
                                if let Some(task) = guard.tasks.pop_front() {
                                    break task;
                                }
                                if guard.shutdown {
                                    return;
                                }
                                guard = match worker_queue.1.wait(guard) {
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
            match handle {
                Ok(handle) => handles.push(handle),
                Err(error) => {
                    // Thread creation failed after some siblings had already
                    // started. Close the queue and join them so a failed
                    // initialization never leaks idle worker threads.
                    if let Ok(mut guard) = queue.0.lock() {
                        guard.shutdown = true;
                        queue.1.notify_all();
                    }
                    for handle in handles {
                        let _ = handle.join();
                    }
                    return Err(format!("无法创建 {name} 工作线程 {index}：{error}"));
                }
            }
        }
        Ok(Self { queue })
    }

    fn spawn(&self, task: impl FnOnce(JobToken) + Send + 'static) -> Result<JobHandle, String> {
        let token = JobToken(Arc::new(AtomicBool::new(false)));
        let handle = JobHandle(token.clone());
        match self.queue.0.lock() {
            Ok(mut queue) => {
                if queue.shutdown {
                    return Err("工作池已关闭，无法提交任务".to_owned());
                }
                queue.tasks.push_back(Task {
                    token,
                    run: Box::new(task),
                });
                self.queue.1.notify_one();
                Ok(handle)
            }
            // A poisoned worker queue cannot be trusted to have consumed the
            // task. Report the failure instead of leaving the UI waiting on a
            // receiver whose sender is still alive inside the abandoned closure.
            Err(_) => Err("工作池任务队列不可用：锁已损坏".to_owned()),
        }
    }
}

type PoolSlot = OnceLock<Mutex<Option<Arc<WorkerPool>>>>;

static CAPTURE: PoolSlot = OnceLock::new();
static CPU: PoolSlot = OnceLock::new();
static NETWORK: PoolSlot = OnceLock::new();
static UIA: PoolSlot = OnceLock::new();

fn pool(slot: &'static PoolSlot, name: &str, threads: usize) -> Result<Arc<WorkerPool>, String> {
    let mut guard = slot
        .get_or_init(|| Mutex::new(None))
        .lock()
        .map_err(|_| format!("无法访问 {name} 工作池：锁已损坏"))?;
    if let Some(pool) = guard.as_ref() {
        return Ok(Arc::clone(pool));
    }
    let pool = Arc::new(WorkerPool::start(name, threads)?);
    *guard = Some(Arc::clone(&pool));
    Ok(pool)
}

pub(crate) fn spawn_capture(task: impl FnOnce() + Send + 'static) -> Result<JobHandle, String> {
    pool(&CAPTURE, "capture", 1)?.spawn(move |_| task())
}

pub(crate) fn spawn_cpu(task: impl FnOnce(JobToken) + Send + 'static) -> Result<JobHandle, String> {
    pool(&CPU, "cpu", 2)?.spawn(task)
}

pub(crate) fn spawn_network(task: impl FnOnce() + Send + 'static) -> Result<JobHandle, String> {
    pool(&NETWORK, "network", 1)?.spawn(move |_| task())
}

/// UI Automation queries run on one dedicated thread (ADR-0030) because a
/// cross-process provider can block; the UI thread and capture pool stay free.
pub(crate) fn spawn_uia(task: impl FnOnce(JobToken) + Send + 'static) -> Result<JobHandle, String> {
    pool(&UIA, "uia", 1)?.spawn(task)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use super::*;

    #[test]
    fn cancelling_a_queued_task_prevents_it_from_running() {
        let pool = WorkerPool::start("test", 1).expect("start test worker");
        let (release_tx, release_rx) = std::sync::mpsc::sync_channel::<()>(0);
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let _blocker = pool
            .spawn(move |_| {
                let _ = release_rx.recv();
                let _ = done_tx.send(());
            })
            .expect("spawn blocker");
        let ran = Arc::new(AtomicBool::new(false));
        let ran_in_task = Arc::clone(&ran);
        let cancelled = pool
            .spawn(move |_| {
                ran_in_task.store(true, Ordering::Release);
            })
            .expect("spawn cancelled task");
        cancelled.cancel();
        release_tx.send(()).expect("release worker");
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("blocker completes");
        std::thread::sleep(Duration::from_millis(50));
        assert!(!ran.load(Ordering::Acquire));
    }

    #[test]
    fn worker_pool_rejects_zero_threads() {
        let error = WorkerPool::start("test-empty", 0).err().expect("must fail");
        assert!(error.contains("大于零"), "{error}");
    }

    #[test]
    fn stopped_worker_pool_rejects_new_tasks_instead_of_stranding_them() {
        let pool = WorkerPool::start("test-stopped", 1).expect("start test worker");
        {
            let mut queue = pool.queue.0.lock().expect("lock queue");
            queue.shutdown = true;
            pool.queue.1.notify_all();
        }
        let error = pool
            .spawn(|_| {})
            .err()
            .expect("a shut-down pool must reject new tasks");
        assert!(error.contains("关闭"), "{error}");
    }
}
