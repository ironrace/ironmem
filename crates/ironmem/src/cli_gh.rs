//! The CLI owns signal handling. Library callers supply their own cancellation
//! policy and never register process-wide handlers through GhCli.

use std::path::PathBuf;
use std::process;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::OnceLock;

use ironmem::autopilot::gh::{GhCli, GhOutput, GhRunner};
use ironmem::MemoryError;
use tokio::signal::unix::{signal, SignalKind};

// CLI calls are synchronous and sequential. A single atomic orders signal
// delivery against both spawn and return. Positive values are pending signals.
const IDLE: i32 = 0;
const RUNNING: i32 = -1;
static STATE: AtomicI32 = AtomicI32::new(IDLE);

fn listen() -> std::io::Result<()> {
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut hangup = signal(SignalKind::hangup())?;
    tokio::spawn(async move {
        let received = tokio::select! {
            _ = interrupt.recv() => libc::SIGINT,
            _ = terminate.recv() => libc::SIGTERM,
            _ = hangup.recv() => libc::SIGHUP,
        };
        // Outside a gh call (e.g. while waiting for an IC), exit immediately.
        // Otherwise the running call owns cleanup before exit.
        if STATE.swap(received, Ordering::AcqRel) == IDLE {
            process::exit(128 + received);
        }
    });
    Ok(())
}

pub(super) struct CliGh(GhCli);

impl CliGh {
    pub(super) fn resolve(cwd: impl Into<PathBuf>) -> Result<Self, MemoryError> {
        static LISTENER: OnceLock<std::io::Result<()>> = OnceLock::new();
        let cli = GhCli::resolve(cwd)?;
        LISTENER.get_or_init(listen).as_ref().map_err(|e| {
            MemoryError::Validation(format!("could not listen for gh interrupts: {e}"))
        })?;
        Ok(Self(cli))
    }
}

impl GhRunner for CliGh {
    fn run(&mut self, args: &[String]) -> Result<GhOutput, MemoryError> {
        match STATE.compare_exchange(IDLE, RUNNING, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => (),
            Err(RUNNING) => return Err(MemoryError::Validation("concurrent CLI gh calls".into())),
            Err(signal) => process::exit(128 + signal),
        }
        let result = self
            .0
            .run_cancellable(args, || STATE.load(Ordering::Acquire) > 0);
        if let Err(signal) =
            STATE.compare_exchange(RUNNING, IDLE, Ordering::AcqRel, Ordering::Acquire)
        {
            eprintln!("gh interrupted. Check GitHub before retrying a write.");
            process::exit(128 + signal);
        }
        result
    }
}
