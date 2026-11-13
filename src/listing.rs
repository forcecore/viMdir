//! One directory reader for the process. Requests coalesce per browser, and
//! cancelled reads stop between filesystem calls. A stalled mount cannot spawn
//! an unbounded number of threads or retain unbounded directory listings.
use crate::files::{self, Listing, Sort};
use anyhow::Result;
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
};

pub struct Request {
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
    jobs: Mutex<VecDeque<Job>>,
    ready: Condvar,
}

fn queue() -> &'static Arc<Queue> {
    static QUEUE: OnceLock<Arc<Queue>> = OnceLock::new();
    QUEUE.get_or_init(|| {
        let queue = Arc::new(Queue::default());
        let worker = queue.clone();
        std::thread::Builder::new()
            .name("directory-reader".into())
            .spawn(move || {
                loop {
                    let job = {
                        let mut jobs = worker.jobs.lock().unwrap();
                        while jobs.is_empty() {
                            jobs = worker.ready.wait(jobs).unwrap();
                        }
                        jobs.pop_front().unwrap()
                    };
                    let cancelled = || job.owner.load(Ordering::Relaxed) != job.generation;
                    if cancelled() {
                        continue;
                    }
                    let request = job.request;
                    let result = files::list(
                        &request.path,
                        request.hidden,
                        request.sort,
                        request.reverse,
                        &request.query,
                        cancelled,
                    );
                    if !cancelled() {
                        // The receiver may have closed while a filesystem call was blocked.
                        let _ = job.reply.send((job.generation, result));
                    }
                }
            })
            .expect("start directory reader");
        queue
    })
}

pub struct Reader {
    ready: Option<(u64, Result<Listing>)>,
    owner: Arc<AtomicU64>,
    sender: mpsc::Sender<(u64, Result<Listing>)>,
    receiver: mpsc::Receiver<(u64, Result<Listing>)>,
}

impl Reader {
    pub fn new() -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            ready: None,
            owner: Arc::new(AtomicU64::new(0)),
            sender,
            receiver,
        }
    }

    pub fn cancel(&self) {
        self.owner.fetch_add(1, Ordering::Relaxed);
        queue()
            .jobs
            .lock()
            .unwrap()
            .retain(|j| !Arc::ptr_eq(&j.owner, &self.owner));
        while self.receiver.try_recv().is_ok() {}
    }

    pub fn start(&mut self, request: Request) {
        self.cancel();
        queue().jobs.lock().unwrap().push_back(Job {
            owner: self.owner.clone(),
            generation: self.owner.load(Ordering::Relaxed),
            request,
            reply: self.sender.clone(),
        });
        queue().ready.notify_one();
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
    }
}
