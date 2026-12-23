//! The parent supplies the module over private pipes. Stdout is protocol-only.
use std::{io, path::PathBuf, process::ExitCode};

use agistack_ptc_wasm::{
    process::{serve, serve_on_demand},
    ptc::{init_request_worker, init_worker, restrict_worker_umask},
};
use tokio::io::{AsyncRead, AsyncWrite, BufReader};

async fn run(
    input: impl AsyncRead + Unpin,
    output: impl AsyncWrite + Unpin,
    request: Option<bool>,
) -> io::Result<()> {
    let input = BufReader::new(input);
    match request {
        Some(empty) => serve_on_demand(input, output, empty).await,
        None => serve(input, output).await,
    }
}

// Tokio's portable stdin/stdout use blocking tasks. For actual Unix pipes,
// register both ends directly with the reactor, including the callback path.
#[cfg(unix)]
async fn serve_pipes(request: Option<bool>) -> io::Result<()> {
    use std::os::fd::AsFd;
    use tokio::net::unix::pipe::{Receiver, Sender};

    let reader = Receiver::from_owned_fd(io::stdin().as_fd().try_clone_to_owned()?)?;
    let writer = Sender::from_owned_fd(io::stdout().as_fd().try_clone_to_owned()?)?;
    run(reader, writer, request).await
}

#[cfg(not(unix))]
async fn serve_pipes(request: Option<bool>) -> io::Result<()> {
    run(tokio::io::stdin(), tokio::io::stdout(), request).await
}

// Both engines yield on fuel intervals. Keep pipe I/O, resumptions and the
// spare on one run queue. Native compilation has its own thread.
#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    restrict_worker_umask();
    let mut args = std::env::args_os().skip(1).peekable();
    let on_request = args.next_if(|arg| arg == "--on-request").is_some();
    let directory = match (args.next(), args.next(), args.next()) {
        (None, None, None) => None,
        (Some(flag), Some(dir), None) if flag == "--mount-cache" => Some(PathBuf::from(dir)),
        _ => return ExitCode::FAILURE,
    };
    let request = if on_request {
        let Ok(empty) = init_request_worker(directory.as_deref()) else {
            return ExitCode::FAILURE;
        };
        Some(empty)
    } else {
        if init_worker(directory.as_deref()).is_err() {
            return ExitCode::FAILURE;
        }
        None
    };
    match serve_pipes(request).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}
