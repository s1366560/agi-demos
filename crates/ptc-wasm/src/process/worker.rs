//! The sole pipe driver owns correlation, writes and bounded task admission.
//! Guests receive only a per-invocation callback channel.
use std::collections::HashMap;
use std::io;

use agistack_plugin_abi::PluginError;
use futures::{stream, StreamExt};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot};
use tokio::task::{self, AbortHandle, JoinSet};
use tokio::time::{sleep_until, Duration, Instant};

use super::startup::{prepare, Mode, Running};
use super::*;

type Reply = Result<Value, PluginError>;

struct PendingCall {
    task: task::Id,
    id: u64,
    call_id: u32,
    call: HostCall,
    reply: oneshot::Sender<Reply>,
}

pub(crate) struct Callbacks {
    id: u64,
    call_id: u32,
    calls: mpsc::Sender<PendingCall>,
}

impl Callbacks {
    pub(crate) async fn request(&mut self, call: HostCall) -> wasmtime::Result<Reply> {
        // The Wasm import budget is enforced before dispatching here.
        self.call_id += 1;
        let (reply, result) = oneshot::channel();
        self.calls
            .send(PendingCall {
                task: task::id(),
                id: self.id,
                call_id: self.call_id,
                call,
                reply,
            })
            .await
            .map_err(|_| wasmtime::Error::msg("plugin host disconnected"))?;
        result
            .await
            .map_err(|_| wasmtime::Error::msg("plugin callback cancelled"))
    }
}

struct Invocation {
    handle: AbortHandle,
    allow_prefetch: bool,
    // The import is synchronous from the guest's perspective, so each live
    // invocation has at most one pending host call.
    waiting: Option<(u32, oneshot::Sender<Reply>)>,
}

/// Validate or preflight a package with the native engine.
pub async fn serve(
    input: impl AsyncRead + Unpin,
    output: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    drive(input, output, Mode::Preflight).await
}

/// Serve a verified package on its first authorized request.
pub async fn serve_on_demand(
    input: impl AsyncRead + Unpin,
    output: impl AsyncWrite + Unpin,
    empty_cache: bool,
) -> io::Result<()> {
    drive(input, output, Mode::Request { empty_cache }).await
}

#[cfg(test)]
pub(crate) async fn serve_portable(
    input: impl AsyncRead + Unpin,
    output: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    drive(input, output, Mode::Portable).await
}

async fn drive(
    mut input: impl AsyncRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
    mode: Mode,
) -> io::Result<()> {
    let Some(frame) = read_handshake(&mut input).await? else {
        return Ok(());
    };
    let engine = crate::ptc::worker_engine().map_err(io::Error::other)?;
    let Ok(prepared) = prepare(frame, engine, mode).await else {
        return write_frame(&mut output, &WorkerFrame::Rejected).await;
    };
    write_frame(&mut output, &WorkerFrame::Ready { version: VERSION }).await?;
    let Some(running) = prepared else {
        return Ok(());
    };
    serve_ready(input, output, running).await
}

// Don't compete for CPU with a short burst of calls, or launch a compiler
// for a mount that immediately shuts down. Continuous traffic must not
// prevent promotion. A cache lookup already in progress needs no delay.
enum CompileStart {
    Waiting,
    Quiet { idle: Instant, latest: Instant },
    Started,
}

impl CompileStart {
    fn completed(&mut self, now: Instant) {
        let idle = now + Duration::from_millis(75);
        match self {
            Self::Waiting => {
                *self = Self::Quiet {
                    idle,
                    latest: now + Duration::from_secs(1),
                }
            }
            Self::Quiet { idle: deadline, .. } => *deadline = idle,
            Self::Started => {}
        }
    }

    async fn wait(&mut self) {
        if let Self::Quiet { idle, latest } = self {
            sleep_until((*idle).min(*latest)).await;
            *self = Self::Started;
        }
    }
}

pub(super) async fn serve_ready(
    input: impl AsyncRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
    Running {
        mut module,
        mut promotion,
        cold_compile,
    }: Running,
) -> io::Result<()> {
    let mut compiler = if cold_compile {
        CompileStart::Waiting
    } else {
        CompileStart::Started
    };
    let mut served = false;
    // Preserve partially read frames when a callback or task completes first.
    let requests = stream::try_unfold(input, |mut reader| async move {
        let frame = read_host_frame(&mut reader).await?;
        Ok::<_, io::Error>(frame.map(|frame| (frame, reader)))
    });
    futures::pin_mut!(requests);
    let (calls, mut callbacks) = mpsc::channel::<PendingCall>(MAX_IN_FLIGHT);
    let mut tasks = JoinSet::<(u64, Reply)>::new();
    let mut active = HashMap::<u64, Invocation>::new();
    loop {
        let mut prefetch = false;
        let outbound = tokio::select! {
            // A guest that times out on bytecode must still get a chance to
            // run natively on subsequent calls. Never replay this invocation.
            next = async {
                compiler.wait().await;
                promotion.as_mut().unwrap().await
            }, if promotion.is_some() && !matches!(compiler, CompileStart::Waiting) => {
                let next = next.map_err(|_| io::Error::other("native activation failed"))?;
                let old = std::mem::replace(&mut module, next);
                old.shutdown().await;
                promotion = None;
                WorkerFrame::Promoted
            }
            request = requests.next() => match request.transpose()? {
                None | Some(HostFrame::Shutdown) => {
                    tasks.shutdown().await;
                    module.shutdown().await;
                    return Ok(());
                }
                Some(HostFrame::Invoke { id, kind, request, config }) => {
                    if active.contains_key(&id) || kind != 2 {
                        return Err(invalid_frame());
                    }
                    if tasks.len() >= MAX_IN_FLIGHT {
                        WorkerFrame::Response { id, result: Err(PluginError::new("busy", "plugin host busy")) }
                    } else {
                        let channel = Callbacks { id, call_id: 0, calls: calls.clone() };
                        let allow_prefetch = served && module.matches_settings(&config);
                        let invoke = module.invoke(config, request, channel);
                        let handle = tasks.spawn(async move { (id, invoke.await) });
                        active.insert(id, Invocation { handle, allow_prefetch, waiting: None });
                        continue;
                    }
                }
                Some(HostFrame::Reply { id, call_id, result }) => {
                    let Some(job) = active.get_mut(&id) else {
                        // A late response to an already cancelled or timed-out request.
                        continue;
                    };
                    let (expected, reply) = job.waiting.take().ok_or_else(invalid_frame)?;
                    if call_id != expected {
                        return Err(invalid_frame());
                    }
                    let _ = reply.send(result);
                    continue;
                }
                Some(HostFrame::Cancel { id }) => {
                    if let Some(job) = active.remove(&id) {
                        job.handle.abort();
                        if promotion.is_some() {
                            compiler.completed(Instant::now());
                        }
                    }
                    continue;
                }
                Some(_) => return Err(invalid_frame()),
            },
            Some(call) = callbacks.recv() => {
                let Some(job) = active.get_mut(&call.id) else { continue };
                if job.handle.id() != call.task || call.reply.is_closed() {
                    continue;
                }
                // On fast local callbacks, priming a Wasmi spare on the single-threaded
                // reactor competes directly with completing the active response. Only
                // overlap mid-callback priming on the native engine.
                prefetch = module.is_native() && job.allow_prefetch && call.call_id == 1;
                job.waiting = Some((call.call_id, call.reply));
                WorkerFrame::Call { id: call.id, call_id: call.call_id, call: call.call }
            }
            Some(completed) = tasks.join_next_with_id(), if !tasks.is_empty() => {
                let (task, (id, result)) = match completed {
                    Ok(value) => value,
                    Err(error) if error.is_cancelled() => continue,
                    Err(_) => return Err(io::Error::other("plugin task failed")),
                };
                if active.get(&id).is_none_or(|job| job.handle.id() != task) {
                    continue;
                }
                let allow = active.remove(&id).is_some_and(|job| job.allow_prefetch);
                if promotion.is_some() {
                    compiler.completed(Instant::now());
                }
                served |= result.is_ok();
                prefetch = allow && result.is_ok() && active.is_empty();
                WorkerFrame::Response { id, result }
            }
        };
        write_frame(&mut output, &outbound).await?;
        // A one-off call leaves no spare. On repeat traffic, prime once the frame
        // is flushed and no active guest is competing for the single reactor thread.
        if prefetch && active.values().all(|job| job.waiting.is_some()) {
            module.prepare_spare();
        }
    }
}
