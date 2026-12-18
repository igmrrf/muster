//! Background worker for AI requests (ticket 22). The UI thread sends [`AiJob`]s and drains
//! [`AiEvent`]s; requests run on a private current-thread Tokio runtime, stream deltas back as
//! they arrive, and stop at once when the job's [`CancelToken`] fires (`esc`).

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use muster_ai::{CancelToken, ChatResponse, Prepared, Transport};

/// One request to run.
#[derive(Debug, Clone)]
pub struct AiJob {
    pub job: u64,
    pub prepared: Box<Prepared>,
    pub cancel: CancelToken,
}

/// Progress delivered back to the model.
#[derive(Debug, Clone, PartialEq)]
pub enum AiEvent {
    /// Streamed text.
    Delta { job: u64, text: String },
    /// Finished (`Err` carries a user-facing message; never a key).
    Finished {
        job: u64,
        result: Result<ChatResponse, String>,
        cancelled: bool,
    },
}

/// Handle to the worker thread.
pub struct AiWorker {
    jobs: tokio::sync::mpsc::UnboundedSender<AiJob>,
    events: Receiver<AiEvent>,
}

impl AiWorker {
    /// Start the worker thread.
    #[must_use]
    pub fn spawn() -> Self {
        let (jobs, mut job_rx) = tokio::sync::mpsc::unbounded_channel::<AiJob>();
        let (ev_tx, events) = mpsc::channel::<AiEvent>();
        thread::Builder::new()
            .name("muster-ai".into())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    return;
                };
                rt.block_on(async move {
                    let transport = match Transport::new() {
                        Ok(t) => Arc::new(t),
                        Err(e) => {
                            while let Some(job) = job_rx.recv().await {
                                let _ = ev_tx.send(AiEvent::Finished {
                                    job: job.job,
                                    result: Err(e.to_string()),
                                    cancelled: false,
                                });
                            }
                            return;
                        }
                    };
                    while let Some(job) = job_rx.recv().await {
                        let tx = ev_tx.clone();
                        let transport = Arc::clone(&transport);
                        tokio::spawn(run_job(transport, job, tx));
                    }
                });
            })
            .ok();
        Self { jobs, events }
    }

    /// Queue a job.
    pub fn send(&self, job: AiJob) {
        let _ = self.jobs.send(job);
    }

    /// Non-blocking drain of finished work.
    pub fn drain(&self) -> Vec<AiEvent> {
        self.events.try_iter().collect()
    }
}

async fn run_job(transport: Arc<Transport>, job: AiJob, tx: Sender<AiEvent>) {
    let id = job.job;
    let delta_tx = tx.clone();
    let mut on_delta = move |d: &str| {
        let _ = delta_tx.send(AiEvent::Delta {
            job: id,
            text: d.to_owned(),
        });
    };
    let result =
        muster_ai::session::run(&transport, &job.prepared, &mut on_delta, &job.cancel).await;
    let cancelled = matches!(result, Err(muster_ai::AiError::Cancelled));
    let _ = tx.send(AiEvent::Finished {
        job: id,
        result: result.map_err(|e| e.to_string()),
        cancelled,
    });
}
