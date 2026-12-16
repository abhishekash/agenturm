//! The local lease owner multiplexes source polls and OTLP commits on one store.

use super::{
    CollectionReport, ConfiguredCollector, WatchReport, trace_receiver::CollectorReceiver,
};
use agenturm_kernel::ExtensionId;
use agenturm_runtime::{ProcessConfig, ProcessSource};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::thread;
use std::time::{Duration, Instant};

struct SourceStartResult {
    source: ExtensionId,
    config: ProcessConfig,
    result: Result<ProcessSource, String>,
}

pub(super) fn run(
    mut collector: ConfiguredCollector,
    interval: Duration,
    delay_first_poll: bool,
    stop: &Arc<AtomicBool>,
    receiver_issue: impl Fn(String) + Clone + Send + 'static,
    mut private_work: impl FnMut(&ConfiguredCollector),
    mut report: impl FnMut(CollectionReport) -> Result<(), String>,
) -> Result<WatchReport, String> {
    let runtime_issue = receiver_issue.clone();
    let (receiver, inbox) = match CollectorReceiver::start(Arc::clone(stop), runtime_issue) {
        Ok((receiver, inbox)) => (Some(receiver), Some(inbox)),
        Err(error) => {
            // Another local application/store may use the port. Keep native
            // collection and saved history available, as in the old cockpit.
            receiver_issue(error);
            (None, None)
        }
    };
    let (source_starts, source_start_results) = mpsc::sync_channel::<SourceStartResult>(16);
    let mut cycles = 0;
    let mut had_failures = false;
    let mut refresh = Instant::now()
        + if delay_first_poll {
            interval
        } else {
            Duration::ZERO
        };
    let outcome = (|| {
        while !stop.load(Ordering::Relaxed) {
            private_work(&collector);
            while let Ok(result) = source_start_results.try_recv() {
                collector.complete_pending_source_start(
                    result.source,
                    result.config,
                    result.result,
                );
                refresh = Instant::now();
            }
            launch_pending_sources(&mut collector, &source_starts);
            let now = Instant::now();
            if now >= refresh || collector.watch_due(now) {
                let current = collector.refresh();
                had_failures |= current.has_failures();
                report(current)?;
                cycles += 1;
                refresh = Instant::now() + interval;
            }
            // Bounded sleep also makes signal shutdown and deferred adapter
            // startup observable when there are no exports to wake the loop.
            // Watcher deadlines are bounded by the same loop cap so dirty
            // hints wake the normal admitted refresh early without a scan.
            let now = Instant::now();
            let until_watch = collector
                .watch_next_deadline()
                .map_or(Duration::MAX, |at| at.saturating_duration_since(now));
            let wait = refresh
                .saturating_duration_since(now)
                .min(until_watch)
                .min(Duration::from_millis(25));
            if let Some(inbox) = &inbox {
                match inbox.recv_timeout(wait) {
                    Ok(export) => export.commit(&mut collector.store),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => thread::sleep(wait),
                }
            } else {
                thread::sleep(wait);
            }
        }
        Ok(WatchReport {
            cycles,
            had_failures,
        })
    })();

    stop.store(true, Ordering::Relaxed);
    if let Some(inbox) = inbox {
        // Finish already accepted requests before shutting down the socket
        // and releasing the lease, even if a report write failed.
        for export in inbox {
            export.commit(&mut collector.store);
        }
    }
    drop(receiver);
    outcome
}

fn launch_pending_sources(
    collector: &mut ConfiguredCollector,
    results: &mpsc::SyncSender<SourceStartResult>,
) {
    for (source, config) in collector.take_pending_source_starts() {
        let worker_config = config.clone();
        let event_config = config.clone();
        let source_for_event = source.clone();
        let results = results.clone();
        let started = thread::Builder::new()
            .name("agenturm-source-start".into())
            .spawn(move || {
                let result = ProcessSource::spawn(worker_config).map_err(|error| error.to_string());
                let _ = results.send(SourceStartResult {
                    source: source_for_event,
                    config: event_config,
                    result,
                });
            });
        if let Err(error) = started {
            collector.complete_pending_source_start(
                source,
                config,
                Err(format!("start source adapter worker failed: {error}")),
            );
        }
    }
}
