//! One shared local reader and an isolated reader per SFTP connection. Requests coalesce per browser, and
//! cancelled reads stop between filesystem calls. A stalled mount cannot spawn
//! an unbounded number of threads or retain unbounded directory listings.
use crate::{
    files::{self, Listing, Sort},
    remote::Remote,
};
use anyhow::Result;
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
};

pub struct Request {
    pub remote: Option<Arc<Remote>>,
    pub path: PathBuf,
    pub hidden: bool,
    pub sort: Sort,
    pub reverse: bool,
    pub query: String,
}

struct Job {
    owner: Arc<AtomicU64>,
    generation: u64,
    request: Request,
    reply: mpsc::Sender<(u64, Result<Listing>)>,
}

#[derive(Default)]
struct Queue {
    closed: AtomicBool,
    jobs: Mutex<VecDeque<Job>>,
    ready: Condvar,
}

fn queue() -> &'static Arc<Queue> {
    static QUEUE: OnceLock<Arc<Queue>> = OnceLock::new();
    QUEUE.get_or_init(|| start_queue("directory-reader"))
}

fn start_queue(name: &str) -> Arc<Queue> {
    let queue = Arc::new(Queue::default());
    let worker = queue.clone();
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            loop {
                let job = {
                    let mut jobs = worker.jobs.lock().unwrap();
                    while jobs.is_empty() && !worker.closed.load(Ordering::Relaxed) {
                        jobs = worker.ready.wait(jobs).unwrap();
                    }
                    if worker.closed.load(Ordering::Relaxed) {
                        return;
                    }
                    jobs.pop_front().unwrap()
                };
                let cancelled = || job.owner.load(Ordering::Relaxed) != job.generation;
                if cancelled() {
                    continue;
                }
                let request = job.request;
                let result = if let Some(remote) = request.remote {
                    remote.list(
                        &request.path,
                        request.hidden,
                        request.sort,
                        request.reverse,
                        &request.query,
                        cancelled,
                    )
                } else {
                    files::list(
                        &request.path,
                        request.hidden,
                        request.sort,
                        request.reverse,
                        &request.query,
                        cancelled,
                    )
                };
                if !cancelled() {
                    // The receiver may have closed while a filesystem call was blocked.
                    let _ = job.reply.send((job.generation, result));
                }
            }
        })
        .expect("start directory reader");
    queue
}

pub struct Reader {
    queue: Arc<Queue>,
    owns_queue: bool,
    ready: Option<(u64, Result<Listing>)>,
    owner: Arc<AtomicU64>,
    sender: mpsc::Sender<(u64, Result<Listing>)>,
    receiver: mpsc::Receiver<(u64, Result<Listing>)>,
}

impl Reader {
    pub fn new() -> Self {
        Self::with_queue(queue().clone())
    }

    pub fn remote() -> Self {
        let mut reader = Self::with_queue(start_queue("sftp-directory-reader"));
        reader.owns_queue = true;
        reader
    }

    fn with_queue(queue: Arc<Queue>) -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            queue,
            owns_queue: false,
            ready: None,
            owner: Arc::new(AtomicU64::new(0)),
            sender,
            receiver,
        }
    }

    pub fn cancel(&self) {
        self.owner.fetch_add(1, Ordering::Relaxed);
        self.queue
            .jobs
            .lock()
            .unwrap()
            .retain(|j| !Arc::ptr_eq(&j.owner, &self.owner));
        while self.receiver.try_recv().is_ok() {}
    }

    pub fn start(&mut self, request: Request) {
        self.cancel();
        self.queue.jobs.lock().unwrap().push_back(Job {
            owner: self.owner.clone(),
            generation: self.owner.load(Ordering::Relaxed),
            request,
            reply: self.sender.clone(),
        });
        self.queue.ready.notify_one();
        // A tiny bounded fast path avoids a blank frame for cached directories.
        // Slow mounts always return control to the UI within this budget.
        self.ready = match self
            .receiver
            .recv_timeout(std::time::Duration::from_millis(8))
        {
            Ok(reply) => Some(reply),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => panic!("directory reader disconnected"),
        };
    }

    pub fn poll(&mut self) -> Option<Result<Listing>> {
        while let Some((generation, result)) =
            self.ready.take().or_else(|| self.receiver.try_recv().ok())
        {
            if generation == self.owner.load(Ordering::Relaxed) {
                return Some(result);
            }
        }
        None
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.cancel();
        if self.owns_queue {
            let _jobs = self.queue.jobs.lock().unwrap();
            self.queue.closed.store(true, Ordering::Relaxed);
            self.queue.ready.notify_one();
        }
    }
}
