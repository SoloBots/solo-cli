//! Ctrl+C handling for the interactive session.
//!
//! Without a handler, Ctrl+C during a long command (like `ml logs -f`) kills
//! the whole `solo` process. The interactive session installs a handler that
//! only records the press; long running commands check for it and stop, and the
//! session returns to the prompt. Single commands run from the shell keep the
//! default behaviour, where Ctrl+C simply ends the process.

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, bail};
use tokio::sync::Notify;

static INSTALLED: AtomicBool = AtomicBool::new(false);
static PRESSED: AtomicBool = AtomicBool::new(false);
/// Wakes every [`wait`] at the same moment, so nested waits agree on who saw
/// the press first.
static WAKE: Notify = Notify::const_new();

/// Catches Ctrl+C from now on instead of letting it end the process.
pub fn install() -> Result<()> {
    if !INSTALLED.swap(true, Ordering::SeqCst) {
        ctrlc::set_handler(|| {
            PRESSED.store(true, Ordering::SeqCst);
            WAKE.notify_waiters();
        })?;
    }
    Ok(())
}

/// Forgets an earlier press, so it can't cancel the next command.
pub fn reset() {
    PRESSED.store(false, Ordering::SeqCst);
}

/// Whether Ctrl+C was pressed since the last [`reset`].
pub fn pressed() -> bool {
    PRESSED.load(Ordering::SeqCst)
}

/// Resolves once Ctrl+C is pressed. Never resolves when no handler is
/// installed, because then Ctrl+C ends the process anyway.
pub async fn wait() {
    loop {
        // Register before checking the flag, so a press in between still wakes us.
        let woken = WAKE.notified();
        if pressed() {
            return;
        }
        woken.await;
    }
}

/// Runs `future` until it finishes or Ctrl+C is pressed. Dropping the future
/// on Ctrl+C closes its SSH channels, which stops the remote command.
pub async fn cancellable<T>(future: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::select! {
        // Poll the command first, so one that handles Ctrl+C itself (like
        // following a log) gets to finish cleanly.
        biased;
        result = future => result,
        () = wait() => bail!("interrupted"),
    }
}
