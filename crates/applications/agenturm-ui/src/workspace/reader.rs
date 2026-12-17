//! Bounded, latest-intent lanes for reads. Mutating commands never enter a lane.

use super::{WorkspaceRequest, WorkspaceResponse};
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};

pub(super) struct Ticket(pub(super) Arc<AtomicBool>);

impl Drop for Ticket {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

struct Job {
    request: WorkspaceRequest,
    cancelled: Arc<AtomicBool>,
}

#[derive(Default)]
struct Mailbox {
    waiting: Option<Job>,
    closed: bool,
}

pub(super) struct Completion {
    pub(super) cancelled: Arc<AtomicBool>,
    pub(super) finished: bool,
    pub(super) result: Result<WorkspaceResponse, String>,
}

/// The interface has one UI owner and one worker. Each lane can hold at most
/// one running job and one queued replacement, even if its I/O cannot stop.
pub(super) struct Reader {
    mailbox: Arc<(Mutex<Mailbox>, Condvar)>,
    results: mpsc::Receiver<Completion>,
}

impl Reader {
    pub(super) fn spawn<'scope>(
        scope: &'scope std::thread::Scope<'scope, '_>,
        mut load: impl FnMut(WorkspaceRequest, Arc<AtomicBool>) -> Result<WorkspaceResponse, String>
        + Send
        + 'scope,
    ) -> Self {
        Self::spawn_progressive(scope, move |request, cancel, _| load(request, cancel))
    }

    pub(super) fn spawn_progressive<'scope>(
        scope: &'scope std::thread::Scope<'scope, '_>,
        mut load: impl FnMut(
            WorkspaceRequest,
            Arc<AtomicBool>,
            &mut dyn FnMut(WorkspaceResponse) -> bool,
        ) -> Result<WorkspaceResponse, String>
        + Send
        + 'scope,
    ) -> Self {
        let mailbox = Arc::new((Mutex::new(Mailbox::default()), Condvar::new()));
        let worker = Arc::clone(&mailbox);
        // Do not hold up newer deliveries or queue private frames on an
        // unbounded results channel. The UI accepts only a matching ticket.
        let (send, results) = mpsc::sync_channel(1);
        scope.spawn(move || {
            loop {
                let job = {
                    let (lock, ready) = &*worker;
                    let mut mailbox = lock.lock().unwrap();
                    while mailbox.waiting.is_none() && !mailbox.closed {
                        mailbox = ready.wait(mailbox).unwrap();
                    }
                    if mailbox.closed {
                        break;
                    }
                    mailbox.waiting.take().unwrap()
                };
                if job.cancelled.load(Ordering::Acquire) {
                    continue;
                }
                let diag_started = std::time::Instant::now();
                let lane = Arc::as_ptr(&worker) as usize;
                super::d035_diag_event(&format!("reader_start lane={lane}"));
                let result = load(job.request, Arc::clone(&job.cancelled), &mut |response| {
                    !job.cancelled.load(Ordering::Acquire)
                        && send
                            .send(Completion {
                                cancelled: Arc::clone(&job.cancelled),
                                finished: false,
                                result: Ok(response),
                            })
                            .is_ok()
                });
                super::d035_diag_event(&format!(
                    "reader_done lane={lane} us={}",
                    diag_started.elapsed().as_micros()
                ));
                if !job.cancelled.load(Ordering::Acquire)
                    && send
                        .send(Completion {
                            cancelled: job.cancelled,
                            finished: true,
                            result,
                        })
                        .is_err()
                {
                    break;
                }
            }
        });
        Self { mailbox, results }
    }

    pub(super) fn submit(&self, request: WorkspaceRequest) -> Ticket {
        let cancelled = Arc::new(AtomicBool::new(false));
        let (lock, ready) = &*self.mailbox;
        lock.lock().unwrap().waiting = Some(Job {
            request,
            cancelled: Arc::clone(&cancelled),
        });
        ready.notify_one();
        Ticket(cancelled)
    }

    pub(super) fn completed(&self) -> Option<Completion> {
        self.results.try_recv().ok()
    }

    #[cfg(test)]
    pub(super) fn wait_for_completion(&self) -> Completion {
        self.results
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap()
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        let (lock, ready) = &*self.mailbox;
        let mut mailbox = lock.lock().unwrap();
        mailbox.closed = true;
        mailbox.waiting = None;
        ready.notify_one();
    }
}
